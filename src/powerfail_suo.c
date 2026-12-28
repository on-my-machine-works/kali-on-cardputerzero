// SPDX-License-Identifier: GPL-2.0
/*
 * CardputerZero v5 synchronous power-switch / power-fail cutoff driver
 *
 * Hardware topology:
 *   - Physical slide switch connects to the M5IOE1 co-processor (I2C 0x4f).
 *   - When switched OFF, M5IOE1 holds 5V/3.3V alive for PWR_OFF_DELAY
 *     (registers 0xB2..0xB3, 16-bit LE ms, range 200..65535 ms) and pulls
 *     BCM2835 GPIO6 low (falling-edge IRQ).
 *   - M5IOE1 cuts battery power immediately when m5ioe1 pin 11
 *     (disabled-gpios, active-low) is asserted, or when PWR_OFF_DELAY expires.
 *
 * Shutdown sequence on switch-off:
 *   1. Debounce GPIO6 (default 150 ms; abort & re-arm if GPIO6 returned high).
 *   2. Blank LCD backlight immediately for crisp tactile/visual feedback.
 *   3. Close any open vault, and note the cause of the stop if cz-boot-status saves it.
 *      Synchronously flush /boot/firmware and / via sync_filesystem() while
 *      holding s_umount read lock, plus trigger SysRq S for any extra mounts.
 *   4. Trigger SysRq U (emergency read-only remount) and poll sb_rdonly() on
 *      / and /boot/firmware until both superblocks complete SB_RDONLY.
 *   5. Wait ftl_settle_ms (default 60 ms) for the microSD internal flash
 *      controller (FTL) to finish programming NAND pages with stable 3.3V.
 *   6. Assert disabled-gpios to cut M5IOE1 battery power immediately (with a
 *      kernel_power_off() fallback if external 5V keeps rails alive).
 *
 * Clean software poweroff integration (SYS_OFF_MODE_POWER_OFF_PREPARE):
 *   - Lowers M5IOE1 PWR_OFF_DELAY to halted_off_time_ms (250 ms) so flipping
 *     the switch OFF after `systemctl poweroff` cuts battery power promptly,
 *     and asserts disabled-gpios immediately if the switch is already OFF.
 */

#include <linux/atomic.h>
#include <linux/backlight.h>
#include <linux/delay.h>
#include <linux/fs.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/interrupt.h>
#include <linux/ktime.h>
#include <linux/module.h>
#include <linux/namei.h>
#include <linux/notifier.h>
#include <linux/of.h>
#include <linux/path.h>
#include <linux/platform_device.h>
#include <linux/reboot.h>
#include <linux/regmap.h>
#include <linux/rwsem.h>
#include <linux/slab.h>
#include <linux/sysrq.h>
#include <linux/umh.h>
#include <linux/workqueue.h>

#define M5IOE1_REG_OFF_TIME_L		0xB2
#define M5IOE1_REG_OFF_TIME_H		0xB3
#define M5IOE1_OFF_TIME_MIN_MS		200U
#define M5IOE1_OFF_TIME_MAX_MS		65535U
#define DEFAULT_DEBOUNCE_MS		150U
#define LEGACY_DT_DEBOUNCE_MS		500U

static int debounce_ms = -1;
module_param(debounce_ms, int, 0644);
MODULE_PARM_DESC(debounce_ms, "Switch-off software debounce in ms (-1: auto/150 ms)");

static unsigned int off_time_ms = 8000;
module_param(off_time_ms, uint, 0444);
MODULE_PARM_DESC(off_time_ms, "M5IOE1 hardware PWR_OFF_DELAY ceiling in ms (default: 8000)");

static unsigned int halted_off_time_ms = 250;
module_param(halted_off_time_ms, uint, 0644);
MODULE_PARM_DESC(halted_off_time_ms, "M5IOE1 PWR_OFF_DELAY set on clean software poweroff (default: 250)");

static unsigned int ro_wait_ms = 1500;
module_param(ro_wait_ms, uint, 0644);
MODULE_PARM_DESC(ro_wait_ms, "Max wait in ms for emergency R/O remount completion (default: 1500)");

static unsigned int ftl_settle_ms = 60;
module_param(ftl_settle_ms, uint, 0644);
MODULE_PARM_DESC(ftl_settle_ms, "Post-remount microSD FTL settle delay in ms (default: 60)");

struct powerfail_suo_data {
	struct device *dev;
	struct gpio_desc *gpiod;
	struct gpio_desc *disabled_gpiod;
	struct backlight_device *backlight;
	struct regmap *ioe_regmap;
	struct workqueue_struct *wq;
	int irq;
	atomic_t triggered;
	struct work_struct work;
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
				      unsigned int target_ms,
				      unsigned int *readback_ms)
{
	u16 clamped = clamp_off_time_ms(target_ms);
	unsigned int lo = clamped & 0xFF;
	unsigned int hi = (clamped >> 8) & 0xFF;
	unsigned int rb_lo = 0, rb_hi = 0;
	int ret;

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

	if (readback_ms) {
		if (regmap_read(data->ioe_regmap, M5IOE1_REG_OFF_TIME_L, &rb_lo) == 0 &&
		    regmap_read(data->ioe_regmap, M5IOE1_REG_OFF_TIME_H, &rb_hi) == 0)
			*readback_ms = ((rb_hi & 0xFF) << 8) | (rb_lo & 0xFF);
		else
			*readback_ms = clamped;
	}

	return 0;
}

static struct super_block *sync_and_pin_mount(struct device *dev,
					      const char *mnt,
					      struct path *out_path,
					      bool *pinned)
{
	struct super_block *sb;
	int ret;

	*pinned = false;
	ret = kern_path(mnt, LOOKUP_FOLLOW, out_path);
	if (ret)
		return NULL;

	*pinned = true;
	sb = out_path->dentry->d_sb;

	down_read(&sb->s_umount);
	if (!sb_rdonly(sb)) {
		ret = sync_filesystem(sb);
		if (ret)
			dev_warn(dev, "sync_filesystem(%s) returned %d\n", mnt, ret);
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
static void run_helper(struct device *dev, char **argv, const char *busy, ktime_t start)
{
	static char *envp[] = { "PATH=/usr/sbin:/usr/bin:/sbin:/bin", NULL };

	if (!path_exists(busy))
		return;

	/* The switch bypasses systemd. Reserve half the 8 s rail hold for
	 * root writeback, SysRq U and the card, even if userspace stalls.
	 */
	if (call_usermodehelper(argv[0], argv, envp, UMH_NO_WAIT)) {
		dev_warn(dev, "cannot start %s\n", argv[0]);
		return;
	}
	while (path_exists(busy)) {
		if (ktime_ms_delta(ktime_get_boottime(), start) >= 4000) {
			dev_warn(dev, "%s not done at cutoff deadline\n", argv[0]);
			return;
		}
		msleep(20);
	}
	dev_info(dev, "%s done before root sync\n", argv[0]);
}

static void close_vault(struct device *dev, ktime_t start)
{
	static char *argv[] = { "/usr/bin/cz-vault", "lock", "--force", NULL };

	run_helper(dev, argv, "/dev/mapper/cz_vault", start);
}

/* The file is only there after `cz-boot-status persist on`. */
static void note_powerfail(struct device *dev, ktime_t start)
{
	static char *argv[] = { "/usr/bin/cz-boot-status", "stop", "powerfail", NULL };

	run_helper(dev, argv, "/var/lib/cz-boot/open", start);
}

static void powerfail_suo_work(struct work_struct *work)
{
	struct powerfail_suo_data *data =
		container_of(work, struct powerfail_suo_data, work);
	int db_cfg = READ_ONCE(debounce_ms);
	unsigned int db_ms = (db_cfg >= 0) ? (unsigned int)db_cfg : DEFAULT_DEBOUNCE_MS;
	unsigned int wait_limit_ms = READ_ONCE(ro_wait_ms);
	unsigned int settle_ms = READ_ONCE(ftl_settle_ms);
	struct path root_path, boot_path;
	bool root_pinned = false, boot_pinned = false;
	struct super_block *root_sb, *boot_sb;
	unsigned int waited_ms = 0;
	ktime_t t_start;
	s64 elapsed_ms;
	int val;

	if (db_ms)
		msleep(db_ms);

	/*
	 * Raw level on GPIO6:
	 *   0 -> power switch is OFF / power-fail active
	 *   1 -> power switch returned ON (bounce / cancelled)
	 */
	val = gpiod_get_raw_value_cansleep(data->gpiod);
	if (val < 0) {
		dev_err(data->dev, "failed to read powerfail gpio: %d\n", val);
		atomic_set(&data->triggered, 0);
		enable_irq(data->irq);
		return;
	}

	if (val > 0) {
		dev_info(data->dev,
			 "powerfail transient cleared during %u ms debounce\n",
			 db_ms);
		atomic_set(&data->triggered, 0);
		enable_irq(data->irq);
		return;
	}

	t_start = ktime_get_boottime();

	/* Blank LCD backlight first for immediate user feedback. */
	if (data->backlight)
		backlight_device_set_brightness(data->backlight, 0);

	close_vault(data->dev, t_start);
	note_powerfail(data->dev, t_start);

	/*
	 * 1. Synchronous VFS + journal flush on /boot/firmware (FAT32) and / (ext4)
	 *    before remounting read-only.
	 */
	boot_sb = sync_and_pin_mount(data->dev, "/boot/firmware",
				     &boot_path, &boot_pinned);
	root_sb = sync_and_pin_mount(data->dev, "/",
				     &root_path, &root_pinned);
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

	while (waited_ms < wait_limit_ms) {
		if (is_sb_confirmed_readonly(root_sb) &&
		    is_sb_confirmed_readonly(boot_sb))
			break;
		msleep(10);
		waited_ms += 10;
	}

	if (boot_pinned)
		path_put(&boot_path);
	if (root_pinned)
		path_put(&root_path);

	/*
	 * 3. Give the microSD card's internal flash translation layer (FTL) a
	 *    brief window to finish programming NAND pages with stable 3.3V.
	 */
	if (settle_ms)
		msleep(settle_ms);

	elapsed_ms = ktime_ms_delta(ktime_get_boottime(), t_start);
	dev_emerg(data->dev,
		  "power-off sync+ro finished in %lld ms (ro_wait=%u ms); cutting rail\n",
		  elapsed_ms, waited_ms);

	/* 4. Assert M5IOE1 disabled pin (active-low) to cut battery power. */
	if (data->disabled_gpiod)
		gpiod_set_value_cansleep(data->disabled_gpiod, 1);

	/*
	 * Normally M5IOE1 removes 5V/3.3V within a few milliseconds.
	 * If external USB-C power keeps rails alive, halt cleanly rather than
	 * leaving a read-only system running with a dark screen.
	 */
	msleep(500);
	kernel_power_off();
}

static irqreturn_t powerfail_suo_irq_handler(int irq, void *dev_id)
{
	struct powerfail_suo_data *data = dev_id;

	if (atomic_xchg(&data->triggered, 1))
		return IRQ_HANDLED;

	disable_irq_nosync(data->irq);
	queue_work(data->wq, &data->work);

	return IRQ_HANDLED;
}

static int powerfail_sys_off_prepare(struct sys_off_data *sys_data)
{
	struct powerfail_suo_data *data = sys_data->cb_data;
	unsigned int halt_ms = READ_ONCE(halted_off_time_ms);

	if (atomic_xchg(&data->triggered, 1))
		return NOTIFY_DONE;

	disable_irq(data->irq);

	if (data->backlight)
		backlight_device_set_brightness(data->backlight, 0);

	/*
	 * Shorten M5IOE1 PWR_OFF_DELAY on clean software shutdown so sliding
	 * the physical switch OFF after CPU halt cuts battery power in ~0.25 s.
	 */
	powerfail_set_ioe_off_time(data, halt_ms, NULL);

	/* If the physical switch is already OFF, cut battery rail immediately. */
	if (data->disabled_gpiod &&
	    gpiod_get_raw_value_cansleep(data->gpiod) == 0)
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

	cancel_work_sync(&data->work);
	destroy_workqueue(data->wq);
}

static void powerfail_bind_ioe_regmap(struct powerfail_suo_data *data)
{
	struct device *dev = data->dev;
	struct device_node *np;
	struct i2c_client *i2c;
	unsigned int rb_ms = 0;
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

	ret = powerfail_set_ioe_off_time(data, off_time_ms, &rb_ms);
	if (ret)
		dev_warn(dev, "failed to set M5IOE1 PWR_OFF_DELAY: %d\n", ret);
	else
		dev_info(dev, "M5IOE1 PWR_OFF_DELAY set to %u ms (readback=%u ms)\n",
			 clamp_off_time_ms(off_time_ms), rb_ms);
}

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
	INIT_WORK(&data->work, powerfail_suo_work);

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
	 */
	data->wq = alloc_workqueue("powerfail_suo",
				   WQ_UNBOUND | WQ_HIGHPRI | WQ_MEM_RECLAIM, 1);
	if (!data->wq)
		return -ENOMEM;

	ret = devm_add_action_or_reset(dev, powerfail_destroy_wq, data);
	if (ret)
		return ret;

	ret = devm_register_sys_off_handler(dev,
					    SYS_OFF_MODE_POWER_OFF_PREPARE,
					    SYS_OFF_PRIO_LOW,
					    powerfail_sys_off_prepare,
					    data);
	if (ret)
		dev_warn(dev, "failed to register sys-off prepare handler: %d\n", ret);

	ret = devm_request_irq(dev, data->irq, powerfail_suo_irq_handler,
			       0, dev_name(dev), data);
	if (ret)
		return dev_err_probe(dev, ret,
				     "failed to request irq %d\n", data->irq);

	platform_set_drvdata(pdev, data);

	dev_info(dev,
		 "probed: irq=%d, debounce=%d ms, off_time=%u ms, ro_wait=%u ms, settle=%u ms\n",
		 data->irq, debounce_ms, clamp_off_time_ms(off_time_ms),
		 ro_wait_ms, ftl_settle_ms);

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
	},
};

module_platform_driver(powerfail_suo_driver);

MODULE_AUTHOR("dianjixz <dianjixz@m5stack.com>");
MODULE_DESCRIPTION("CardputerZero synchronous power-fail sync/remount-ro/cutoff driver");
MODULE_VERSION("3");
MODULE_LICENSE("GPL");
