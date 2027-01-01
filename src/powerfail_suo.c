// SPDX-License-Identifier: GPL-2.0
/*
 * CardputerZero v5 synchronous power-switch / power-fail driver
 *
 * Hardware topology:
 *   - The slide switch feeds BCM2835 GPIO6 (low = OFF), the PWR_DET input of the M5IOE1
 *     co-processor (I2C 0x4f), and, through diode D6, the enable line of the main rail.
 *   - The M5IOE1 holds the same enable line with PYG14_PWR_EN. Its GPIO_LOCK protects that
 *     pin, so Linux cannot cut the rail. The rail drops only when the switch is OFF and the
 *     hold time is over (PWR_OFF_DELAY, 0xB2..0xB3, 16-bit LE ms, range 200..65535).
 *   - The M5IOE1 starts that countdown 100 to 150 ms after the switch goes OFF. It cannot
 *     be stopped: the chip clears READY and goes back to POWER_ON only when it is over,
 *     even if the switch is ON again.
 *   - disabled-gpios is m5ioe1 line 11. Lines count from 0, so this is PYG12_LCD_RST, the
 *     reset of the LCD panel (active low). It is not a power control.
 *
 * Shutdown sequence on switch-off:
 *   1. Debounce GPIO6 (default 150 ms). If the switch is ON again, re-arm, and repair READY
 *      and the hold time if the M5IOE1 had started its countdown.
 *   2. Blank LCD backlight immediately for crisp tactile/visual feedback.
 *   3. Close any open vault, and note the cause of the stop if cz-boot-status saves it. The
 *      time for this depends on the hold time that the M5IOE1 really has.
 *      Synchronously flush /boot/firmware and / via sync_filesystem() while
 *      holding s_umount read lock, plus trigger SysRq S for any extra mounts.
 *   4. Trigger SysRq U (emergency read-only remount) and poll sb_rdonly() on
 *      / and /boot/firmware until both superblocks complete SB_RDONLY.
 *   5. Shorten the hold time, but only if all writes and both remounts succeeded. The M5IOE1
 *      uses a new PWR_OFF_DELAY at once and counts it from the start of its countdown, not
 *      from the write. So the new value is at least the time that is already gone plus
 *      ftl_settle_ms (default 600 ms), in which the microSD internal flash controller (FTL)
 *      finishes programming NAND pages with stable 3.3V. It is at least switch_off_hold_ms
 *      (default 3000 ms), which leaves time to see the key LEDs run and to go back to ON.
 *   6. Watch GPIO6 until the rail drops. If the switch is ON again, the rail stays up: restart.
 *
 * Clean software poweroff integration (SYS_OFF_MODE_POWER_OFF_PREPARE):
 *   - Lowers M5IOE1 PWR_OFF_DELAY to halted_off_time_ms (250 ms) so flipping
 *     the switch OFF after `systemctl poweroff` cuts battery power promptly. If the switch is
 *     already OFF, or a countdown can be running, step 5 applies instead.
 *
 * /sys/devices/platform/powerfail/m5ioe1_status (0444) has the identity and the power block of
 * the M5IOE1 as key=value lines. A read never writes to the chip, and never starts an ADC
 * conversion. All readers share one snapshot for 250 ms.
 */

#include <linux/atomic.h>
#include <linux/backlight.h>
#include <linux/blkdev.h>
#include <linux/delay.h>
#include <linux/fs.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/interrupt.h>
#include <linux/jiffies.h>
#include <linux/ktime.h>
#include <linux/minmax.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/namei.h>
#include <linux/notifier.h>
#include <linux/of.h>
#include <linux/path.h>
#include <linux/platform_device.h>
#include <linux/reboot.h>
#include <linux/regmap.h>
#include <linux/rwsem.h>
#include <linux/slab.h>
#include <linux/sysfs.h>
#include <linux/sysrq.h>
#include <linux/umh.h>
#include <linux/workqueue.h>

#define M5IOE1_REG_REV			0x02
#define M5IOE1_REG_POWER		0xB0	/* First of the 16 power registers */
#define M5IOE1_REG_READY		0xB0
#define M5IOE1_REG_OFF_TIME_L		0xB2
#define M5IOE1_REG_OFF_TIME_H		0xB3
#define M5IOE1_REG_PWR_STATE		0xB6
#define M5IOE1_REG_RESERVED		0xB7
#define M5IOE1_REG_DET_VOLT_L		0xBB
#define M5IOE1_REG_DET_VOLT_H		0xBC

/* Only this firmware has the power registers. m5ioe1 makes the same check. */
#define M5IOE1_REV_C154			0x5A
#define M5IOE1_READY_BIT		BIT(0)
#define M5IOE1_STATE_POWER_ON		1
#define M5IOE1_OFF_TIME_MIN_MS		200U
#define M5IOE1_OFF_TIME_MAX_MS		65535U
#define DEFAULT_DEBOUNCE_MS		150U
#define LEGACY_DT_DEBOUNCE_MS		500U

/* The longest wait for the vault and the boot note together. */
#define HELPER_MAX_MS			4000U
/* The M5IOE1 default, for when the real hold time is not known. */
#define HOLD_UNKNOWN_MS			2000U
#define HOLD_COMFORTABLE_MS		6000U

#define VAULT_DEV			"/dev/mapper/cz_vault"

#define SWITCH_POLL_MS			20U
/* The chip can see a short pulse a little later than GPIO6 does. */
#define REPAIR_FIRST_MS			300U
#define REPAIR_POLL_MS			250U
#define REPAIR_MARGIN_MS		4000U
#define SNAPSHOT_MS			250U
#define WIFI_RESET_MS			1500U

static int debounce_ms = -1;
module_param(debounce_ms, int, 0644);
MODULE_PARM_DESC(debounce_ms, "Switch-off software debounce in ms (-1: auto/150 ms)");

static unsigned int off_time_ms = 8000;
module_param(off_time_ms, uint, 0444);
MODULE_PARM_DESC(off_time_ms, "M5IOE1 hardware PWR_OFF_DELAY ceiling in ms (default: 8000)");

static unsigned int halted_off_time_ms = 250;
module_param(halted_off_time_ms, uint, 0644);
MODULE_PARM_DESC(halted_off_time_ms, "M5IOE1 PWR_OFF_DELAY set on clean software poweroff with the switch ON (default: 250)");

static unsigned int ro_wait_ms = 1500;
module_param(ro_wait_ms, uint, 0644);
MODULE_PARM_DESC(ro_wait_ms, "Max wait in ms for emergency R/O remount completion (default: 1500)");

static unsigned int ftl_settle_ms = 600;
module_param(ftl_settle_ms, uint, 0644);
MODULE_PARM_DESC(ftl_settle_ms, "Power for the microSD card after its last write in ms (default: 600)");

static unsigned int switch_off_hold_ms = 3000;
module_param(switch_off_hold_ms, uint, 0644);
MODULE_PARM_DESC(switch_off_hold_ms, "Shortest time from switch-off to power-off in ms (default: 3000)");

struct powerfail_suo_data {
	struct device *dev;
	struct gpio_desc *gpiod;
	struct gpio_desc *disabled_gpiod;
	struct backlight_device *backlight;
	struct regmap *ioe_regmap;
	struct workqueue_struct *wq;
	int irq;
	atomic_t triggered;
	ktime_t edge;			/* Of the switch-off that set `triggered` */
	bool stopping;
	struct delayed_work work;

	/* Two writers of PWR_OFF_DELAY would mix their bytes. */
	struct mutex off_time_lock;
	bool cutting;
	unsigned int hold_ms;		/* As read back. 0: not known */

	/* While these two differ, a countdown of the M5IOE1 may still run. */
	atomic_t countdowns;
	int countdowns_over;
	ktime_t countdown_start;
	unsigned long repair_until;
	struct delayed_work repair;

	struct mutex snapshot_lock;
	bool snapshot_taken;
	unsigned long snapshot_until;
	int snapshot_ret;
	u8 ioe_id[3];
	u8 ioe_power[16];
};

static u16 clamp_off_time_ms(unsigned int ms)
{
	if (ms < M5IOE1_OFF_TIME_MIN_MS)
		return M5IOE1_OFF_TIME_MIN_MS;
	if (ms > M5IOE1_OFF_TIME_MAX_MS)
		return M5IOE1_OFF_TIME_MAX_MS;
	return (u16)ms;
}

/*
 * Program M5IOE1 16-bit little-endian PWR_OFF_DELAY (0xB2 = LSB, 0xB3 = MSB).
 * Write order avoids transient 16-bit underflow between the two SMBus writes.
 */
static int powerfail_set_ioe_off_time(struct powerfail_suo_data *data,
				      unsigned int target_ms)
{
	u16 clamped = clamp_off_time_ms(target_ms);
	unsigned int lo = clamped & 0xFF;
	unsigned int hi = (clamped >> 8) & 0xFF;
	unsigned int rb_lo = 0, rb_hi = 0;
	int ret;

	WRITE_ONCE(data->hold_ms, 0);
	if (!data->ioe_regmap)
		return -ENODEV;

	ret = regmap_read(data->ioe_regmap, M5IOE1_REG_OFF_TIME_H, &rb_hi);
	if (ret)
		return ret;

	if (hi >= (rb_hi & 0xFF)) {
		ret = regmap_write(data->ioe_regmap, M5IOE1_REG_OFF_TIME_H, hi);
		if (ret)
			return ret;
		ret = regmap_write(data->ioe_regmap, M5IOE1_REG_OFF_TIME_L, lo);
		if (ret)
			return ret;
	} else {
		ret = regmap_write(data->ioe_regmap, M5IOE1_REG_OFF_TIME_L, lo);
		if (ret)
			return ret;
		ret = regmap_write(data->ioe_regmap, M5IOE1_REG_OFF_TIME_H, hi);
		if (ret)
			return ret;
	}

	ret = regmap_read(data->ioe_regmap, M5IOE1_REG_OFF_TIME_L, &rb_lo);
	if (ret)
		return ret;
	ret = regmap_read(data->ioe_regmap, M5IOE1_REG_OFF_TIME_H, &rb_hi);
	if (ret)
		return ret;
	WRITE_ONCE(data->hold_ms, ((rb_hi & 0xFF) << 8) | (rb_lo & 0xFF));

	return 0;
}

static bool countdown_may_run(struct powerfail_suo_data *data)
{
	return atomic_read(&data->countdowns) != READ_ONCE(data->countdowns_over);
}

/* A countdown from a short OFF pulse goes on, so a switch-off soon after it has less time. */
static unsigned int hold_left_ms(struct powerfail_suo_data *data)
{
	unsigned int hold_ms = READ_ONCE(data->hold_ms);
	s64 gone_ms;

	if (!countdown_may_run(data))
		return hold_ms;
	gone_ms = ktime_ms_delta(ktime_get_boottime(), data->countdown_start);

	return gone_ms < hold_ms ? hold_ms - (unsigned int)gone_ms : 0;
}

/*
 * When the M5IOE1 started its countdown, at the earliest. A countdown from an earlier pulse goes
 * on, so a newer edge does not count until that one is over. False if the start is not known, as
 * in a countdown from before the driver was loaded.
 */
static bool countdown_origin(struct powerfail_suo_data *data, ktime_t *origin)
{
	if (countdown_may_run(data))
		*origin = data->countdown_start;
	else if (atomic_read(&data->triggered))
		*origin = data->edge;
	else
		*origin = 0;

	return *origin != 0;
}

/*
 * The M5IOE1 compares the new value with the time since its countdown started, and cuts the rail
 * at once if that much is gone. The card needs power after its last write, so count from there.
 */
static void powerfail_shorten_hold(struct powerfail_suo_data *data, ktime_t origin)
{
	unsigned int hold_ms;
	s64 gone_ms, target_ms;

	mutex_lock(&data->off_time_lock);
	hold_ms = data->hold_ms;
	gone_ms = ktime_ms_delta(ktime_get_boottime(), origin);
	target_ms = max_t(s64, READ_ONCE(switch_off_hold_ms),
			  gone_ms + READ_ONCE(ftl_settle_ms));
	if (target_ms < hold_ms) {
		WRITE_ONCE(data->cutting, true);
		powerfail_set_ioe_off_time(data, (unsigned int)target_ms);
	}
	mutex_unlock(&data->off_time_lock);

	dev_info(data->dev, "hold time %u ms, %lld ms gone, wanted %lld ms\n",
		 hold_ms, gone_ms, target_ms);
}

/* The rest of the hold time is for root writeback, SysRq U and the card. */
static unsigned int helper_limit_ms(unsigned int hold_ms)
{
	if (!hold_ms)
		hold_ms = HOLD_UNKNOWN_MS;
	if (hold_ms < HOLD_COMFORTABLE_MS)
		return hold_ms / 5;

	return min(hold_ms / 2, HELPER_MAX_MS);
}

/*
 * After a short OFF pulse the M5IOE1 can have cleared READY, which leaves the key LEDs in their
 * boot sequence, and reset the hold time. Both can be set again only in POWER_ON, and the chip
 * gets there when its countdown is over. So this polls, and the switch works in the meantime.
 */
static int powerfail_repair_ioe(struct powerfail_suo_data *data)
{
	struct regmap *map = data->ioe_regmap;
	unsigned int rev, state, ready, lo, hi;
	bool repaired = false;
	int ret;

	ret = regmap_read(map, M5IOE1_REG_REV, &rev);
	if (ret)
		return ret;
	if (rev != M5IOE1_REV_C154)
		return 0;

	ret = regmap_read(map, M5IOE1_REG_PWR_STATE, &state);
	if (ret)
		return ret;
	if (state != M5IOE1_STATE_POWER_ON)
		return -EAGAIN;

	ret = regmap_read(map, M5IOE1_REG_OFF_TIME_L, &lo);
	if (!ret)
		ret = regmap_read(map, M5IOE1_REG_OFF_TIME_H, &hi);
	if (ret)
		return ret;

	if ((hi << 8 | lo) != clamp_off_time_ms(off_time_ms) || !READ_ONCE(data->hold_ms)) {
		mutex_lock(&data->off_time_lock);
		ret = data->cutting ? 0 : powerfail_set_ioe_off_time(data, off_time_ms);
		mutex_unlock(&data->off_time_lock);
		if (ret)
			return ret;
		repaired = true;
	}

	ret = regmap_read(map, M5IOE1_REG_READY, &ready);
	if (ret)
		return ret;
	if (!(ready & M5IOE1_READY_BIT)) {
		ret = regmap_write(map, M5IOE1_REG_READY, M5IOE1_READY_BIT);
		if (ret)
			return ret;
		repaired = true;
	}

	if (repaired)
		dev_info(data->dev, "M5IOE1 is in POWER_ON again: hold time %u ms, READY set\n",
			 READ_ONCE(data->hold_ms));
	return 0;
}

static void powerfail_repair_work(struct work_struct *work)
{
	struct powerfail_suo_data *data =
		container_of(to_delayed_work(work), struct powerfail_suo_data, repair);
	int countdowns = atomic_read(&data->countdowns);
	int ret = powerfail_repair_ioe(data);

	if (!ret) {
		WRITE_ONCE(data->countdowns_over, countdowns);
		return;
	}
	if (READ_ONCE(data->stopping) || READ_ONCE(data->cutting))
		return;
	if (time_after(jiffies, READ_ONCE(data->repair_until))) {
		dev_warn(data->dev, "M5IOE1 does not go back to POWER_ON: %d\n", ret);
		return;
	}
	queue_delayed_work(data->wq, &data->repair, msecs_to_jiffies(REPAIR_POLL_MS));
}

/* `start` is when the countdown can have started, at the earliest. */
static void powerfail_queue_repair(struct powerfail_suo_data *data, ktime_t start,
				   unsigned int delay_ms)
{
	if (!data->ioe_regmap)
		return;
	if (!countdown_may_run(data))
		data->countdown_start = start;
	atomic_inc(&data->countdowns);
	WRITE_ONCE(data->repair_until,
		   jiffies + msecs_to_jiffies(clamp_off_time_ms(off_time_ms) + REPAIR_MARGIN_MS));
	mod_delayed_work(data->wq, &data->repair, msecs_to_jiffies(delay_ms));
}

static struct super_block *sync_and_pin_mount(struct device *dev,
					      const char *mnt,
					      struct path *out_path,
					      int *err)
{
	struct super_block *sb;
	int ret;

	*err = kern_path(mnt, LOOKUP_FOLLOW, out_path);
	if (*err)
		return NULL;

	sb = out_path->dentry->d_sb;

	down_read(&sb->s_umount);
	if (!sb_rdonly(sb)) {
		ret = sync_filesystem(sb);
		if (ret)
			dev_warn(dev, "sync_filesystem(%s) returned %d\n", mnt, ret);
		*err = ret;
	}
	up_read(&sb->s_umount);

	return sb;
}

static bool is_sb_confirmed_readonly(struct super_block *sb)
{
	bool ro;

	if (!sb)
		return true;
	if (!down_read_trylock(&sb->s_umount))
		return false;
	ro = sb_rdonly(sb);
	up_read(&sb->s_umount);
	return ro;
}

/* The flusher could still write a dirty page of the partition later. */
static int flush_partition(struct super_block *sb)
{
	return sb ? sync_blockdev(sb->s_bdev) : 0;
}

static void ensure_sysrq_sync_remount_enabled(void)
{
	int mask = sysrq_mask();
	const int need = SYSRQ_ENABLE_SYNC | SYSRQ_ENABLE_REMOUNT;

	if (mask != 1 && (mask & need) != need)
		sysrq_toggle_support(mask | need);
}

static bool path_exists(const char *name)
{
	struct path path;

	if (kern_path(name, LOOKUP_FOLLOW, &path))
		return false;
	path_put(&path);
	return true;
}

/* Does nothing without `busy`. The helper removes `busy` when it is done. */
static void run_helper(struct device *dev, char **argv, const char *busy, ktime_t start,
		       unsigned int limit_ms)
{
	static char *envp[] = { "PATH=/usr/sbin:/usr/bin:/sbin:/bin", NULL };

	if (!path_exists(busy))
		return;

	/* The switch bypasses systemd, and userspace can stall. */
	if (call_usermodehelper(argv[0], argv, envp, UMH_NO_WAIT)) {
		dev_warn(dev, "cannot start %s\n", argv[0]);
		return;
	}
	while (path_exists(busy)) {
		if (ktime_ms_delta(ktime_get_boottime(), start) >= limit_ms) {
			dev_warn(dev, "%s not done at cutoff deadline\n", argv[0]);
			return;
		}
		msleep(20);
	}
	dev_info(dev, "%s done before root sync\n", argv[0]);
}

static void close_vault(struct device *dev, ktime_t start, unsigned int limit_ms)
{
	static char *argv[] = { "/usr/bin/cz-vault", "lock", "--force", NULL };

	run_helper(dev, argv, VAULT_DEV, start, limit_ms);
}

/* The file is only there after `cz-boot-status persist on`. */
static void note_powerfail(struct device *dev, ktime_t start, unsigned int limit_ms)
{
	static char *argv[] = { "/usr/bin/cz-boot-status", "stop", "powerfail", NULL };

	run_helper(dev, argv, "/var/lib/cz-boot/open", start, limit_ms);
}

static unsigned int debounce_time_ms(void)
{
	int ms = READ_ONCE(debounce_ms);

	return ms >= 0 ? (unsigned int)ms : DEFAULT_DEBOUNCE_MS;
}

static bool switch_is_on(struct powerfail_suo_data *data)
{
	return gpiod_get_raw_value_cansleep(data->gpiod) > 0;
}

static void powerfail_rearm(struct powerfail_suo_data *data)
{
	atomic_set(&data->triggered, 0);
	if (!READ_ONCE(data->stopping))
		enable_irq(data->irq);
}

/* The file systems are read-only now, and the switch keeps the rail up. */
static void powerfail_restart(struct powerfail_suo_data *data, ktime_t start)
{
	/* systemd runs it before a restart. Without it, Wi-Fi can be dead after the start. */
	static char *argv[] = {
		"/usr/lib/systemd/system-shutdown/cz-cyw43439-reset", "reboot", NULL
	};
	static char *envp[] = { "PATH=/usr/sbin:/usr/bin:/sbin:/bin", NULL };

	dev_info(data->dev, "power switch is ON again after %lld ms; restarting\n",
		 ktime_ms_delta(ktime_get_boottime(), start));

	/* Until this driver loads again, nothing else undoes these two. */
	if (data->disabled_gpiod)
		gpiod_set_value_cansleep(data->disabled_gpiod, 0);
	if (data->cutting)
		powerfail_set_ioe_off_time(data, off_time_ms);
	if (path_exists(argv[0]) && !call_usermodehelper(argv[0], argv, envp, UMH_NO_WAIT))
		msleep(WIFI_RESET_MS);
	kernel_restart(NULL);
}

static void powerfail_suo_work(struct work_struct *work)
{
	struct powerfail_suo_data *data =
		container_of(to_delayed_work(work), struct powerfail_suo_data, work);
	unsigned int wait_limit_ms = READ_ONCE(ro_wait_ms);
	struct path root_path, boot_path;
	int root_err, boot_err;
	bool root_pinned, boot_pinned, saved, origin_known;
	struct super_block *root_sb, *boot_sb;
	unsigned int waited_ms = 0;
	unsigned int hold_ms, limit_ms;
	ktime_t t_start, origin;
	int val;

	/*
	 * Raw level on GPIO6:
	 *   0 -> power switch is OFF / power-fail active
	 *   1 -> power switch returned ON (bounce / cancelled)
	 */
	val = gpiod_get_raw_value_cansleep(data->gpiod);
	if (val < 0) {
		dev_err(data->dev, "failed to read powerfail gpio: %d\n", val);
		powerfail_rearm(data);
		return;
	}

	if (val > 0) {
		dev_info(data->dev,
			 "powerfail transient cleared during %u ms debounce\n",
			 debounce_time_ms());
		powerfail_queue_repair(data, data->edge, REPAIR_FIRST_MS);
		powerfail_rearm(data);
		return;
	}

	t_start = ktime_get_boottime();
	origin_known = countdown_origin(data, &origin);
	hold_ms = hold_left_ms(data);
	limit_ms = helper_limit_ms(hold_ms);

	/* Blank LCD backlight first for immediate user feedback. */
	if (data->backlight)
		backlight_device_set_brightness(data->backlight, 0);

	close_vault(data->dev, t_start, limit_ms);
	note_powerfail(data->dev, t_start, limit_ms);

	/*
	 * 1. Synchronous VFS + journal flush on /boot/firmware (FAT32) and / (ext4)
	 *    before remounting read-only.
	 */
	boot_sb = sync_and_pin_mount(data->dev, "/boot/firmware",
				     &boot_path, &boot_err);
	root_sb = sync_and_pin_mount(data->dev, "/",
				     &root_path, &root_err);
	boot_pinned = boot_sb;
	root_pinned = root_sb;
	if (boot_sb == root_sb)
		boot_sb = NULL;

	/*
	 * 2. Trigger SysRq S (for any extra block mounts) followed by SysRq U
	 *    (emergency SB_RDONLY | SB_FORCE remount on system_wq), and actively
	 *    wait until the superblocks confirm SB_RDONLY.
	 */
	ensure_sysrq_sync_remount_enabled();
	handle_sysrq('s');
	msleep(20);
	handle_sysrq('u');

	for (;;) {
		saved = is_sb_confirmed_readonly(root_sb) && is_sb_confirmed_readonly(boot_sb);
		if (saved || waited_ms >= wait_limit_ms)
			break;
		msleep(10);
		waited_ms += 10;
	}
	/* An open vault can write past a read-only remount: its loop device has the file open. */
	saved = saved && !path_exists(VAULT_DEV) &&
		!root_err && (!boot_err || boot_err == -ENOENT) &&
		!flush_partition(boot_sb) && !flush_partition(root_sb);

	if (boot_pinned)
		path_put(&boot_path);
	if (root_pinned)
		path_put(&root_path);

	dev_emerg(data->dev,
		  "power-off sync+ro %s in %lld ms (ro_wait=%u ms, hold=%u ms, helpers=%u ms)\n",
		  saved ? "finished" : "NOT finished",
		  ktime_ms_delta(ktime_get_boottime(), t_start), waited_ms, hold_ms, limit_ms);

	if (switch_is_on(data)) {
		powerfail_restart(data, t_start);
		return;
	}

	/* 3. Nothing writes to the card any more. Without proof of that, keep the whole hold time. */
	if (saved && origin_known)
		powerfail_shorten_hold(data, origin);
	if (data->disabled_gpiod)
		gpiod_set_value_cansleep(data->disabled_gpiod, 1);

	/*
	 * 4. Wait for the rail to drop. A halted system with the switch ON would look dead, so
	 *    watch the switch for as long as the M5IOE1 can hold the rail. If the rail is still
	 *    up after that, something else powers it: halt cleanly.
	 */
	hold_ms = max(hold_ms, HOLD_UNKNOWN_MS) + 1000;
	for (waited_ms = 0; waited_ms < hold_ms; waited_ms += SWITCH_POLL_MS) {
		if (switch_is_on(data)) {
			powerfail_restart(data, t_start);
			return;
		}
		msleep(SWITCH_POLL_MS);
	}
	kernel_power_off();
}

static irqreturn_t powerfail_suo_irq_handler(int irq, void *dev_id)
{
	struct powerfail_suo_data *data = dev_id;

	if (atomic_xchg(&data->triggered, 1))
		return IRQ_HANDLED;

	data->edge = ktime_get_boottime();
	disable_irq_nosync(data->irq);
	queue_delayed_work(data->wq, &data->work, msecs_to_jiffies(debounce_time_ms()));

	return IRQ_HANDLED;
}

/* The switch is ON, and no countdown runs or is about to start. */
static bool powerfail_is_idle(struct powerfail_suo_data *data)
{
	unsigned int state;

	return !atomic_read(&data->triggered) && !countdown_may_run(data) && switch_is_on(data) &&
	       data->ioe_regmap && !regmap_read(data->ioe_regmap, M5IOE1_REG_PWR_STATE, &state) &&
	       state == M5IOE1_STATE_POWER_ON;
}

static int powerfail_sys_off_prepare(struct sys_off_data *sys_data)
{
	struct powerfail_suo_data *data = sys_data->cb_data;
	ktime_t origin;

	/* The switch-off work came here through kernel_power_off(), and did all this. */
	if (current_work() == &data->work.work)
		return NOTIFY_DONE;

	WRITE_ONCE(data->stopping, true);
	disable_irq(data->irq);
	cancel_delayed_work_sync(&data->work);
	cancel_delayed_work_sync(&data->repair);

	if (data->backlight)
		backlight_device_set_brightness(data->backlight, 0);

	/*
	 * Shorten M5IOE1 PWR_OFF_DELAY on clean software shutdown so sliding
	 * the physical switch OFF after CPU halt cuts battery power in ~0.25 s.
	 * In a countdown, that would cut it now.
	 */
	if (powerfail_is_idle(data))
		powerfail_set_ioe_off_time(data, READ_ONCE(halted_off_time_ms));
	else if (countdown_origin(data, &origin))
		powerfail_shorten_hold(data, origin);

	/* With the switch already OFF, the rail drops soon. Keep the panel dark until then. */
	if (data->disabled_gpiod && !switch_is_on(data))
		gpiod_set_value_cansleep(data->disabled_gpiod, 1);

	return NOTIFY_DONE;
}

static void powerfail_put_i2c_dev(void *ptr)
{
	put_device((struct device *)ptr);
}

static void powerfail_destroy_wq(void *ptr)
{
	struct powerfail_suo_data *data = ptr;

	destroy_workqueue(data->wq);
}

/* Runs before devm frees the IRQ: the work calls enable_irq(). */
static void powerfail_quiesce(void *ptr)
{
	struct powerfail_suo_data *data = ptr;

	WRITE_ONCE(data->stopping, true);
	disable_irq(data->irq);
	cancel_delayed_work_sync(&data->work);
	cancel_delayed_work_sync(&data->repair);
}

static void powerfail_bind_ioe_regmap(struct powerfail_suo_data *data)
{
	struct device *dev = data->dev;
	struct device_node *np;
	struct i2c_client *i2c;
	int ret;

	np = of_parse_phandle(dev->of_node, "disabled-gpios", 0);
	if (!np)
		return;

	i2c = of_find_i2c_device_by_node(np);
	of_node_put(np);
	if (!i2c)
		return;

	ret = devm_add_action_or_reset(dev, powerfail_put_i2c_dev, &i2c->dev);
	if (ret)
		return;

	data->ioe_regmap = dev_get_regmap(&i2c->dev, NULL);
	if (!data->ioe_regmap) {
		dev_warn(dev, "m5ioe1 regmap unavailable; keeping default PWR_OFF_DELAY\n");
		return;
	}

	ret = powerfail_set_ioe_off_time(data, off_time_ms);
	if (ret)
		dev_warn(dev, "failed to set M5IOE1 PWR_OFF_DELAY: %d\n", ret);
	else
		dev_info(dev, "M5IOE1 PWR_OFF_DELAY set to %u ms (readback=%u ms)\n",
			 clamp_off_time_ms(off_time_ms), data->hold_ms);
}

static int powerfail_read_snapshot(struct powerfail_suo_data *data)
{
	struct regmap *map = data->ioe_regmap;
	u8 *volt = &data->ioe_power[M5IOE1_REG_DET_VOLT_L - M5IOE1_REG_POWER];
	unsigned int val, i;
	int ret;

	if (!map)
		return -ENODEV;

	for (i = 0; i < ARRAY_SIZE(data->ioe_id); i++) {
		ret = regmap_read(map, i, &val);
		if (ret)
			return ret;
		data->ioe_id[i] = val;
	}
	if (data->ioe_id[M5IOE1_REG_REV] != M5IOE1_REV_C154)
		return 0;

	for (i = 0; i < ARRAY_SIZE(data->ioe_power); i++) {
		if (i == M5IOE1_REG_RESERVED - M5IOE1_REG_POWER)
			continue;
		ret = regmap_read(map, M5IOE1_REG_POWER + i, &val);
		if (ret)
			return ret;
		data->ioe_power[i] = val;
	}

	/* The voltage can change between the reads of its two bytes. */
	for (i = 0; i < 3; i++) {
		ret = regmap_read(map, M5IOE1_REG_DET_VOLT_L, &val);
		if (ret)
			return ret;
		volt[0] = val;
		ret = regmap_read(map, M5IOE1_REG_DET_VOLT_H, &val);
		if (ret)
			return ret;
		if (volt[1] == val)
			break;
		volt[1] = val;
	}

	return 0;
}

static ssize_t m5ioe1_status_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct powerfail_suo_data *data = dev_get_drvdata(dev);
	const u8 *id = data->ioe_id, *r = data->ioe_power;
	int len = 0, ret;

	ret = mutex_lock_interruptible(&data->snapshot_lock);
	if (ret)
		return ret;

	/* An error is kept too: each read of a blocked bus takes seconds. */
	if (!data->snapshot_taken || time_after_eq(jiffies, data->snapshot_until)) {
		data->snapshot_ret = powerfail_read_snapshot(data);
		data->snapshot_until = jiffies + msecs_to_jiffies(SNAPSHOT_MS);
		data->snapshot_taken = true;
	}
	ret = data->snapshot_ret;
	if (ret)
		goto out;

	len = sysfs_emit(buf, "uid=0x%04x\nrev=0x%02x\n", id[1] << 8 | id[0], id[2]);
	if (id[2] == M5IOE1_REV_C154)
		len += sysfs_emit_at(buf, len,
				     "ready=%u\ngpio_lock=%u\npwr_off_delay_ms=%u\npwr_det_th_mv=%u\n"
				     "pwr_state=%u\nhw_version=0x%02x\npwr_led_status=0x%02x\n"
				     "minor_version=0x%02x\npwr_det_mv=%u\n"
				     "key_led1=%u\nkey_led2=%u\nkey_led3=%u\n",
				     r[0] & 1, r[1] & 1, r[3] << 8 | r[2], r[5] << 8 | r[4],
				     r[6], r[8], r[9], r[10], r[12] << 8 | r[11],
				     r[13], r[14], r[15]);
out:
	mutex_unlock(&data->snapshot_lock);
	return ret ? ret : len;
}
static DEVICE_ATTR_RO(m5ioe1_status);

static struct attribute *powerfail_suo_attrs[] = {
	&dev_attr_m5ioe1_status.attr,
	NULL
};
ATTRIBUTE_GROUPS(powerfail_suo);

static int powerfail_suo_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct powerfail_suo_data *data;
	u32 dt_debounce = 0;
	int ret;

	data = devm_kzalloc(dev, sizeof(*data), GFP_KERNEL);
	if (!data)
		return -ENOMEM;

	data->dev = dev;
	atomic_set(&data->triggered, 0);
	atomic_set(&data->countdowns, 0);
	mutex_init(&data->off_time_lock);
	mutex_init(&data->snapshot_lock);
	INIT_DELAYED_WORK(&data->work, powerfail_suo_work);
	INIT_DELAYED_WORK(&data->repair, powerfail_repair_work);
	platform_set_drvdata(pdev, data);

	if (debounce_ms < 0) {
		if (of_property_read_u32(dev->of_node, "debounce-ms", &dt_debounce) == 0 &&
		    dt_debounce > 0 && dt_debounce < LEGACY_DT_DEBOUNCE_MS)
			debounce_ms = (int)dt_debounce;
		else
			debounce_ms = DEFAULT_DEBOUNCE_MS;
	}

	data->gpiod = devm_gpiod_get(dev, "irq", GPIOD_IN);
	if (IS_ERR(data->gpiod))
		return dev_err_probe(dev, PTR_ERR(data->gpiod),
				     "failed to get irq gpio\n");

	data->disabled_gpiod = devm_gpiod_get_optional(dev, "disabled",
						       GPIOD_OUT_LOW);
	if (IS_ERR(data->disabled_gpiod))
		return dev_err_probe(dev, PTR_ERR(data->disabled_gpiod),
				     "failed to get disabled gpio\n");

	data->backlight = devm_of_find_backlight(dev);
	if (IS_ERR(data->backlight))
		return dev_err_probe(dev, PTR_ERR(data->backlight),
				     "failed to get backlight\n");

	data->irq = platform_get_irq(pdev, 0);
	if (data->irq < 0)
		return data->irq;

	powerfail_bind_ioe_regmap(data);

	/*
	 * Dedicated high-priority unbound workqueue so our shutdown handler
	 * never stalls behind or deadlocks with system_wq (where SysRq U runs).
	 * Two at a time: a repair that waits for a blocked bus must not delay a switch-off.
	 */
	data->wq = alloc_workqueue("powerfail_suo",
				   WQ_UNBOUND | WQ_HIGHPRI | WQ_MEM_RECLAIM, 2);
	if (!data->wq)
		return -ENOMEM;

	ret = devm_add_action_or_reset(dev, powerfail_destroy_wq, data);
	if (ret)
		return ret;

	ret = devm_request_irq(dev, data->irq, powerfail_suo_irq_handler,
			       0, dev_name(dev), data);
	if (ret)
		return dev_err_probe(dev, ret,
				     "failed to request irq %d\n", data->irq);

	ret = devm_add_action_or_reset(dev, powerfail_quiesce, data);
	if (ret)
		return ret;

	ret = devm_register_sys_off_handler(dev,
					    SYS_OFF_MODE_POWER_OFF_PREPARE,
					    SYS_OFF_PRIO_LOW,
					    powerfail_sys_off_prepare,
					    data);
	if (ret)
		dev_warn(dev, "failed to register sys-off prepare handler: %d\n", ret);

	/* After a restart with the switch, a countdown from before it can still run. */
	powerfail_queue_repair(data, 0, 0);

	dev_info(dev,
		 "probed: irq=%d, debounce=%d ms, off_time=%u ms, switch_off=%u ms, ro_wait=%u ms, settle=%u ms\n",
		 data->irq, debounce_ms, clamp_off_time_ms(off_time_ms),
		 switch_off_hold_ms, ro_wait_ms, ftl_settle_ms);

	return 0;
}

static const struct of_device_id powerfail_suo_of_match[] = {
	{ .compatible = "cardputerzero,powerfail-suo" },
	{ }
};
MODULE_DEVICE_TABLE(of, powerfail_suo_of_match);

static struct platform_driver powerfail_suo_driver = {
	.probe  = powerfail_suo_probe,
	.driver = {
		.name = "powerfail-suo",
		.of_match_table = powerfail_suo_of_match,
		.dev_groups = powerfail_suo_groups,
	},
};

module_platform_driver(powerfail_suo_driver);

MODULE_AUTHOR("dianjixz <dianjixz@m5stack.com>");
MODULE_DESCRIPTION("CardputerZero synchronous power-fail sync/remount-ro/cutoff driver");
MODULE_VERSION("5");
MODULE_LICENSE("GPL");
