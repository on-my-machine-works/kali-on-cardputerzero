/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Just enough of the kernel to run powerfail_suo.c as a program, with a fake clock, power switch
 * and M5IOE1. Every linux/ header that the driver includes is this file. Time moves only in
 * advance(), which msleep() calls, and delayed work that is due runs there.
 */
#ifndef FAKE_KERNEL_H
#define FAKE_KERNEL_H

#include <errno.h>
#include <setjmp.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef long long s64;
typedef s64 ktime_t; /* In ms here */
typedef int irqreturn_t;
typedef struct { int v; } atomic_t;

static s64 now;
static jmp_buf the_end;

/* One line of output for each event, with the time. */
static void event(const char *format, ...)
{
	va_list args;

	printf("%lld ", now);
	va_start(args, format);
	vprintf(format, args);
	va_end(args);
	printf("\n");
}

static void end(const char *how)
{
	event("%s", how);
	longjmp(the_end, 1);
}

/* ---- The M5IOE1 and the switch ---- */

enum { POWER_ON = 1, DEBOUNCE, POWER_OFF, OFF_TO_IDLE };

static u8 chip[256];
static int chip_reads, chip_writes, bus_error, bus_error_reg = -1;
static bool switch_on = true, chip_honours_change = true, rail_has_other_power;
/* How much earlier than GPIO6 the chip sees the voltage go. */
static int chip_skew;
static s64 low_since, state_since, hold_from_entry;
/* When the switch moves, in turn: off, on, off, ... */
static s64 switch_moves[8];
static int next_move;

static unsigned int chip_hold(void)
{
	return chip[0xB3] << 8 | chip[0xB2];
}

static void chip_reset_power(void)
{
	chip[0xB2] = 2000 & 0xFF;
	chip[0xB3] = 2000 >> 8;
	chip[0xB6] = POWER_ON;
}

static void chip_step(void)
{
	s64 hold;

	switch (chip[0xB6]) {
	case POWER_ON:
	case DEBOUNCE:
		if (switch_on) {
			chip[0xB6] = POWER_ON;
		} else if (now - low_since < 100 - chip_skew) {
			chip[0xB6] = DEBOUNCE;
		} else {
			chip[0xB6] = POWER_OFF;
			chip[0xB0] = 0;
			state_since = now;
			hold_from_entry = chip_hold();
			event("chip: POWER_OFF, hold %lld", hold_from_entry);
		}
		break;
	case POWER_OFF:
		hold = chip_honours_change ? chip_hold() : hold_from_entry;
		if (now - state_since < hold)
			break;
		if (!switch_on && !rail_has_other_power)
			end("the rail drops");
		chip[0xB6] = OFF_TO_IDLE;
		state_since = now;
		break;
	case OFF_TO_IDLE:
		if (now - state_since >= 100 && switch_on) {
			chip_reset_power();
			event("chip: POWER_ON");
		}
		break;
	}
}

struct regmap { int unused; };
static struct regmap the_regmap;

static int regmap_read(struct regmap *map, unsigned int reg, unsigned int *val)
{
	(void)map;
	chip_reads++;
	if (bus_error && (bus_error_reg < 0 || bus_error_reg == (int)reg))
		return bus_error;
	if (reg > 2 && (reg < 0xB0 || reg > 0xBF || reg == 0xB7))
		event("BUG: read of register 0x%02x", reg);
	*val = chip[reg];
	return 0;
}

static int regmap_write(struct regmap *map, unsigned int reg, unsigned int val)
{
	(void)map;
	chip_writes++;
	if (bus_error && bus_error_reg < 0)
		return bus_error;
	if (reg != 0xB0 && reg != 0xB2 && reg != 0xB3)
		event("BUG: write to register 0x%02x", reg);
	if (reg == 0xB0 && chip[0xB6] != POWER_ON)
		event("BUG: READY set in state %d", chip[0xB6]);
	chip[reg] = val;
	if (reg == 0xB0)
		event("chip: READY=%u", val);
	else
		event("chip: hold=%u", chip_hold());
	return 0;
}

/* ---- Interrupt ---- */

enum { IRQ_HANDLED = 1 };
typedef irqreturn_t (*irq_handler_t)(int, void *);

static irq_handler_t irq_handler;
static void *irq_data;
static int irq_depth;
static bool irq_pending, irq_deaf;

static void irq_edge(void)
{
	if (!irq_handler || irq_deaf)
		return;
	if (irq_depth)
		irq_pending = true;
	else
		irq_handler(1, irq_data);
}

static void disable_irq(int irq) { (void)irq; irq_depth++; }
#define disable_irq_nosync disable_irq

static void enable_irq(int irq)
{
	(void)irq;
	if (!irq_handler)
		event("BUG: enable_irq on a freed IRQ");
	if (!irq_depth)
		event("BUG: enable_irq without disable_irq");
	if (--irq_depth == 0 && irq_pending) {
		irq_pending = false;
		irq_edge();
	}
}

/* ---- Work ---- */

struct work_struct { void (*func)(struct work_struct *); };
struct delayed_work { struct work_struct work; bool pending; s64 due; int running; };
struct workqueue_struct { int unused; };

static struct workqueue_struct the_wq;
static struct delayed_work *works[4];
static int work_count;
static struct work_struct *running_work;

#define INIT_DELAYED_WORK(w, f) do { (w)->work.func = (f); works[work_count++] = (w); } while (0)
#define to_delayed_work(w) container_of(w, struct delayed_work, work)
#define current_work() running_work
#define WQ_UNBOUND 0
#define WQ_HIGHPRI 0
#define WQ_MEM_RECLAIM 0
#define alloc_workqueue(name, flags, active) (&the_wq)

static bool mod_delayed_work(struct workqueue_struct *wq, struct delayed_work *w, unsigned long ms)
{
	(void)wq;
	w->pending = true;
	w->due = now + (s64)ms;
	return true;
}

static bool queue_delayed_work(struct workqueue_struct *wq, struct delayed_work *w, unsigned long ms)
{
	return !w->pending && mod_delayed_work(wq, w, ms);
}

static bool cancel_delayed_work_sync(struct delayed_work *w)
{
	if (w->running)
		end("BUG: a work waits for itself");
	w->pending = false;
	return true;
}

static void destroy_workqueue(struct workqueue_struct *wq)
{
	(void)wq;
	for (int i = 0; i < work_count; i++)
		if (works[i]->pending || works[i]->running)
			event("BUG: the workqueue goes while work %d is pending", i);
}

static void run_due_work(void)
{
	for (int i = 0; i < work_count; i++) {
		struct delayed_work *w = works[i];
		struct work_struct *outer = running_work;

		if (!w->pending || w->running || w->due > now)
			continue;
		w->pending = false;
		w->running = 1;
		running_work = &w->work;
		w->work.func(&w->work);
		running_work = outer;
		w->running = 0;
	}
}

static s64 vault_done_at = -1, vault_takes, readonly_at = -1;
static bool vault_open;

static void advance(s64 ms)
{
	while (ms-- > 0) {
		now++;
		if (next_move < 8 && switch_moves[next_move] && now >= switch_moves[next_move]) {
			next_move++;
			switch_on = !switch_on;
			event("switch: %s", switch_on ? "ON" : "OFF");
			if (!switch_on) {
				low_since = now;
				irq_edge();
			}
		}
		if (vault_open && vault_done_at >= 0 && now >= vault_done_at) {
			vault_open = false;
			event("vault: closed");
		}
		chip_step();
		run_due_work();
	}
}

#define msleep(ms) advance(ms)
#define jiffies ((unsigned long)now)
#define msecs_to_jiffies(ms) ((unsigned long)(ms))
#define time_after(a, b) ((long)((b) - (a)) < 0)
#define time_after_eq(a, b) ((long)((a) - (b)) >= 0)
#define ktime_get_boottime() now
#define ktime_ms_delta(a, b) ((a) - (b))
#define ktime_sub_ms(a, ms) ((a) - (s64)(ms))

/* ---- Files ---- */

struct rw_semaphore { int unused; };
struct block_device { int unused; };
struct super_block { struct rw_semaphore s_umount; struct block_device *s_bdev; const char *name; };
struct dentry { struct super_block *d_sb; };
struct path { struct dentry *dentry; };

static struct super_block root_super = { .name = "/" }, boot_super = { .name = "/boot/firmware" };
static struct dentry root_dentry = { &root_super }, boot_dentry = { &boot_super };

#define LOOKUP_FOLLOW 0
#define down_read(s) ((void)(s))
#define down_read_trylock(s) ((void)(s), true)
#define up_read(s) ((void)(s))
#define path_put(p) ((void)(p))

static int kern_path(const char *name, int flags, struct path *path)
{
	(void)flags;
	path->dentry = strcmp(name, "/boot/firmware") ? &root_dentry : &boot_dentry;
	if (!strcmp(name, "/dev/mapper/cz_vault"))
		return vault_open ? 0 : -ENOENT;
	return strcmp(name, "/var/lib/cz-boot/open") ? 0 : -ENOENT;
}

static int sync_takes = 200, flush_error, remount_takes = 300;
static const char *never_readonly = "", *sync_fails = "";

static bool sb_rdonly(struct super_block *sb)
{
	return strcmp(sb->name, never_readonly) && readonly_at >= 0 && now >= readonly_at;
}

static int sync_filesystem(struct super_block *sb)
{
	event("sync %s", sb->name);
	advance(sync_takes);
	return strcmp(sb->name, sync_fails) ? 0 : -EIO;
}

static int sync_blockdev(struct block_device *bdev)
{
	(void)bdev;
	event("last write");
	return flush_error;
}

enum { SYSRQ_ENABLE_SYNC = 16, SYSRQ_ENABLE_REMOUNT = 32 };
static int sysrq_mask(void) { return 1; }
static int sysrq_toggle_support(int mask) { return mask; }

static void handle_sysrq(u8 key)
{
	event("sysrq %c", key);
	if (key == 'u')
		readonly_at = now + remount_takes;
}

enum { UMH_NO_WAIT };

static int call_usermodehelper(const char *path, char **argv, char **envp, int wait)
{
	(void)envp;
	(void)wait;
	event("run %s %s", path, argv[1]);
	if (strstr(path, "cz-vault"))
		vault_done_at = now + vault_takes;
	return 0;
}

/* ---- Devices ---- */

struct kobject { int unused; };
struct device_node { int unused; };
struct device { struct device_node *of_node; void *drvdata; struct kobject kobj; };
struct platform_device { struct device dev; };
struct i2c_client { struct device dev; };
struct gpio_desc { bool is_switch; };
struct backlight_device { int unused; };
struct attribute { const char *name; };
struct attribute_group { int unused; };
struct device_attribute {
	struct attribute attr;
	ssize_t (*show)(struct device *, struct device_attribute *, char *);
};
struct of_device_id { const char *compatible; };
struct platform_driver {
	int (*probe)(struct platform_device *);
	struct { const char *name; const struct of_device_id *of_match_table;
		 const struct attribute_group **dev_groups; } driver;
};

#define DEVICE_ATTR_RO(n) struct device_attribute dev_attr_##n = { { #n }, n##_show }
#define ATTRIBUTE_GROUPS(n) static const struct attribute_group *n##_groups[] = { \
	(const struct attribute_group *)(const void *)n##_attrs, NULL }
#define module_platform_driver(d) static struct platform_driver *the_driver = &(d)
#define MODULE_DEVICE_TABLE(a, b) struct fake_module_table
#define MODULE_AUTHOR(x) struct fake_module_info
#define MODULE_DESCRIPTION(x) struct fake_module_info
#define MODULE_VERSION(x) struct fake_module_info
#define MODULE_LICENSE(x) struct fake_module_info
#define MODULE_PARM_DESC(a, b) struct fake_module_info
#define module_param(a, b, c) struct fake_module_info

#define container_of(p, t, m) ((t *)((char *)(p) - offsetof(t, m)))
#define ARRAY_SIZE(a) (sizeof(a) / sizeof((a)[0]))
#define BIT(n) (1U << (n))
#define READ_ONCE(x) (x)
#define WRITE_ONCE(x, v) ((x) = (v))
#define min(a, b) ((a) < (b) ? (a) : (b))
#define max(a, b) ((a) > (b) ? (a) : (b))
#define max_t(type, a, b) max((type)(a), (type)(b))
#define IS_ERR(p) ((void)(p), false)
#define PTR_ERR(p) ((int)(intptr_t)(p))
#define GFP_KERNEL 0
#define GPIOD_IN 0
#define GPIOD_OUT_LOW 0
#define NOTIFY_DONE 0

static int atomic_read(atomic_t *a) { return a->v; }
static void atomic_set(atomic_t *a, int v) { a->v = v; }
static void atomic_inc(atomic_t *a) { a->v++; }
static int atomic_xchg(atomic_t *a, int v) { int old = a->v; a->v = v; return old; }

struct mutex { bool held; };
#define mutex_init(m) ((m)->held = false)
static void mutex_lock(struct mutex *m) { if (m->held) end("BUG: deadlock"); m->held = true; }
static int mutex_lock_interruptible(struct mutex *m) { mutex_lock(m); return 0; }
static void mutex_unlock(struct mutex *m) { m->held = false; }

#define dev_log(dev, ...) ((void)(dev), printf("%lld log: ", now), printf(__VA_ARGS__))
#define dev_info dev_log
#define dev_warn dev_log
#define dev_err dev_log
#define dev_emerg dev_log
#define dev_err_probe(dev, err, ...) (dev_log(dev, __VA_ARGS__), (err))

static struct gpio_desc switch_gpio = { true }, lcd_reset_gpio;
static struct backlight_device the_backlight;
static struct i2c_client the_i2c;

static struct gpio_desc *devm_gpiod_get(struct device *dev, const char *name, int flags)
{
	(void)dev;
	(void)name;
	(void)flags;
	return &switch_gpio;
}

static struct gpio_desc *devm_gpiod_get_optional(struct device *dev, const char *name, int flags)
{
	(void)dev;
	(void)name;
	(void)flags;
	return &lcd_reset_gpio;
}

static int gpiod_get_raw_value_cansleep(struct gpio_desc *gpio)
{
	return gpio->is_switch && switch_on;
}

static void gpiod_set_value_cansleep(struct gpio_desc *gpio, int value)
{
	(void)gpio;
	event("lcd reset=%d", value);
}

static void backlight_device_set_brightness(struct backlight_device *bl, unsigned long value)
{
	(void)bl;
	event("backlight=%lu", value);
}

#define devm_of_find_backlight(dev) (&the_backlight)
#define platform_get_irq(pdev, n) 1
#define of_property_read_u32(node, name, out) ((void)(out), -EINVAL)
#define of_parse_phandle(node, name, n) ((struct device_node *)&the_i2c)
#define of_node_put(node) ((void)(node))
#define of_find_i2c_device_by_node(node) ((void)(node), &the_i2c)
#define put_device(dev) ((void)(dev))
#define dev_get_regmap(dev, name) ((void)(dev), &the_regmap)
#define dev_name(dev) "powerfail"
#define dev_get_drvdata(dev) ((dev)->drvdata)
#define platform_set_drvdata(pdev, data) ((pdev)->dev.drvdata = (data))
#define devm_kzalloc(dev, size, flags) calloc(1, size)

/* devm undoes its steps in the reverse order. */
static struct { void (*action)(void *); void *data; } steps[16];
static int step_count;

static int devm_add_action_or_reset(struct device *dev, void (*action)(void *), void *data)
{
	(void)dev;
	steps[step_count].action = action;
	steps[step_count++].data = data;
	return 0;
}

static void free_the_irq(void *unused)
{
	(void)unused;
	for (int i = 0; i < work_count; i++)
		if (works[i]->pending)
			event("BUG: the IRQ goes while work %d is pending", i);
	irq_handler = NULL;
	irq_depth = 0;
	irq_pending = false;
}

static int devm_request_irq(struct device *dev, int irq, irq_handler_t handler, unsigned long flags,
			    const char *name, void *data)
{
	(void)irq;
	(void)flags;
	(void)name;
	irq_handler = handler;
	irq_data = data;
	return devm_add_action_or_reset(dev, free_the_irq, NULL);
}

struct sys_off_data { void *cb_data; };
enum { SYS_OFF_MODE_POWER_OFF_PREPARE, SYS_OFF_PRIO_LOW };

static int (*sys_off)(struct sys_off_data *);
static struct sys_off_data sys_off_arg;

static void drop_sys_off(void *unused) { (void)unused; sys_off = NULL; }

static int devm_register_sys_off_handler(struct device *dev, int mode, int prio,
					 int (*callback)(struct sys_off_data *), void *data)
{
	(void)mode;
	(void)prio;
	sys_off = callback;
	sys_off_arg.cb_data = data;
	return devm_add_action_or_reset(dev, drop_sys_off, NULL);
}

static void kernel_restart(char *command) { (void)command; end("restart"); }

static void kernel_power_off(void)
{
	if (sys_off)
		sys_off(&sys_off_arg);
	end("halt");
}

static int sysfs_emit_at(char *buf, int at, const char *format, ...)
{
	va_list args;
	int len;

	va_start(args, format);
	len = vsnprintf(buf + at, 4096 - (size_t)at, format, args);
	va_end(args);
	return len;
}
#define sysfs_emit(buf, ...) sysfs_emit_at(buf, 0, __VA_ARGS__)

#endif
