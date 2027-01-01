//! CardputerZero ST7789v3 PWM backlight, M5IOE1 expansion rails, Web KVM, and Stealth controls.
//!
//! CardputerZero exposes its ST7789v3 PWM backlight at `/sys/class/backlight/backlight`
//! and its M5IOE1 I2C GPIO/power muxes under `/sys/class/leds/`:
//!   - `ext_5v_out`       : External 5V power rail (`0` = OFF, `1` = ON)
//!   - `grove_5v_out`     : HY2.0-4P Grove 5V rail (`0` = OFF, `1` = ON)
//!   - `grove_fun`        : Grove pin mux (`0` = UART on GPIO14/15, `1` = I2C1 on GPIO2/3,
//!     as M5Stack documents it and as a UART modem on the port confirms)
//!   - `ext_usb_gpio_fun` : Header USB mux (`0` = GPIO23/26 on the header, `1` = port 4 of the
//!     USB hub). It does not change the USB-C port

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

// ── CardputerZero Hardware, Backlight, M5IOE1 Rails & Kali Helpers ─────────

pub mod cz {
    use super::*;

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub enum Rail {
        Ext5v,
        Grove5v,
        GroveMode,
        UsbMux,
    }

    impl Rail {
        fn path(self) -> &'static str {
            match self {
                Rail::Ext5v => "/sys/class/leds/ext_5v_out/brightness",
                Rail::Grove5v => "/sys/class/leds/grove_5v_out/brightness",
                Rail::GroveMode => "/sys/class/leds/grove_fun/brightness",
                Rail::UsbMux => "/sys/class/leds/ext_usb_gpio_fun/brightness",
            }
        }

        const ALL: [Rail; 4] = [Rail::Ext5v, Rail::Grove5v, Rail::GroveMode, Rail::UsbMux];

        /// The Grove mux is a pin of the CPU. The others are behind `i2c-1`.
        fn on_i2c(self) -> bool {
            self != Rail::GroveMode
        }

        /// The row's value, as last read. An old one is read again on a thread, and
        /// [`rails_generation`] tells when that found a change.
        pub fn status(self) -> String {
            let mut rails = rails();
            if !rails.busy && rails.read_at.is_none_or(|at| at.elapsed() >= RAILS_FRESH) {
                start_rails(&mut rails, None);
                rails = rails_soon(rails);
            }
            match rails.shown[self as usize] {
                Shown::Unread => "...".into(),
                Shown::Missing => "N/A".into(),
                Shown::Blocked => "I2C fault".into(),
                Shown::Is(on) => self.label(on).into(),
            }
        }

        /// What the rail's value means, for a value that is set (`on`) or `0`.
        pub(crate) fn label(self, on: bool) -> &'static str {
            match self {
                Rail::Ext5v | Rail::Grove5v => {
                    if on {
                        "< ON >"
                    } else {
                        "< OFF >"
                    }
                }
                // Low routes the Grove pins to the UART and high to I2C1.
                Rail::GroveMode => {
                    if on {
                        "< I2C >"
                    } else {
                        "< UART >"
                    }
                }
                Rail::UsbMux => {
                    if on {
                        "< USB >"
                    } else {
                        "< GPIO >"
                    }
                }
            }
        }

        fn read(self) -> Shown {
            match std::fs::read_to_string(self.path()) {
                Ok(text) => Shown::Is(text.trim().parse::<u32>().unwrap_or(0) != 0),
                Err(_) => Shown::Missing,
            }
        }

        fn write(self, on: bool) {
            let _ = std::fs::write(self.path(), if on { "1" } else { "0" });
        }

        /// Switch the rail over, on a thread, and not while an earlier switch is on its
        /// way. The Cap's 5V stays on while an app uses the Cap, and the error is that
        /// app.
        pub fn toggle(self) -> Result<(), crate::cap_lock::Owner> {
            let mut rails = rails();
            if rails.busy {
                return Ok(());
            }
            if self == Rail::Ext5v && rails.shown[self as usize] == Shown::Is(true) {
                if let Some(owner) = crate::cap_lock::owner() {
                    return Err(owner);
                }
            }
            start_rails(&mut rails, Some(self));
            drop(rails_soon(rails));
            Ok(())
        }

        fn switch(self) {
            match (self, self.read()) {
                // `cz-cap` also lets go of the Cap's pins, which feed a Cap without power.
                (Rail::Ext5v, Shown::Is(true)) => {
                    if !cz_cap(&["release", "--force"]) {
                        let _ = crate::cap_lock::while_free(|| self.write(false));
                    }
                }
                // The LCD can stop when a Cap gets its power.
                (Rail::Ext5v, Shown::Is(false)) => {
                    self.write(true);
                    thread::sleep(CAP_RAMP);
                    cz_cap(&["check-lcd"]);
                }
                (_, Shown::Is(on)) => self.write(!on),
                _ => {}
            }
        }
    }

    /// The 5V of the header needs this long.
    const CAP_RAMP: Duration = Duration::from_millis(30);

    /// Whether `cz-cap` did it.
    fn cz_cap(args: &[&str]) -> bool {
        Command::new("/usr/bin/cz-cap")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    enum Shown {
        Unread,
        /// This device has no such rail.
        Missing,
        /// `i2c-1` does not work.
        Blocked,
        Is(bool),
    }

    struct Rails {
        /// By `Rail as usize`.
        shown: [Shown; 4],
        read_at: Option<Instant>,
        /// A thread reads or switches them.
        busy: bool,
    }

    static RAILS: Mutex<Rails> =
        Mutex::new(Rails { shown: [Shown::Unread; 4], read_at: None, busy: false });
    static RAILS_DONE: Condvar = Condvar::new();
    static RAILS_CHANGED: AtomicU64 = AtomicU64::new(0);
    /// One menu draws several rails.
    const RAILS_FRESH: Duration = Duration::from_millis(300);
    /// A switch and a read of all take 5 ms, so most draws show the new values at once.
    /// On a blocked bus the row says so later.
    const RAILS_SOON: Duration = Duration::from_millis(40);

    fn rails() -> MutexGuard<'static, Rails> {
        RAILS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn rails_soon(rails: MutexGuard<'static, Rails>) -> MutexGuard<'static, Rails> {
        match RAILS_DONE.wait_timeout_while(rails, RAILS_SOON, |r| r.busy) {
            Ok((rails, _)) => rails,
            Err(e) => e.into_inner().0,
        }
    }

    /// Counts the changes found, so the menu can be drawn again when one comes in.
    pub fn rails_generation() -> u64 {
        RAILS_CHANGED.load(Ordering::Relaxed)
    }

    fn start_rails(rails: &mut Rails, switch: Option<Rail>) {
        let work = move || {
            // The LEDs of a blocked bus take many seconds each to read.
            let blocked = crate::i2c_bus::fault().is_some();
            if let Some(rail) = switch.filter(|rail| !(blocked && rail.on_i2c())) {
                rail.switch();
            }
            let shown = Rail::ALL.map(|rail| match blocked && rail.on_i2c() {
                true => Shown::Blocked,
                false => rail.read(),
            });
            let mut rails = self::rails();
            if rails.shown != shown {
                RAILS_CHANGED.fetch_add(1, Ordering::Relaxed);
            }
            *rails = Rails { shown, read_at: Some(Instant::now()), busy: false };
            RAILS_DONE.notify_all();
        };
        rails.busy = thread::Builder::new().name("rails".into()).spawn(work).is_ok();
    }

    fn backlight_dir() -> Option<PathBuf> {
        let primary = Path::new("/sys/class/backlight/backlight");
        if primary.exists() {
            return Some(primary.to_path_buf());
        }
        std::fs::read_dir("/sys/class/backlight").ok()?.flatten().map(|e| e.path()).next()
    }

    fn saved_backlight_raw() -> &'static Mutex<Option<u32>> {
        static SAVED: OnceLock<Mutex<Option<u32>>> = OnceLock::new();
        SAVED.get_or_init(|| Mutex::new(None))
    }

    static BACKLIGHT: OnceLock<crate::watch::Latest<u32>> = OnceLock::new();

    /// The thread that writes the backlight. Its PWM is on the M5IOE1, so a write takes
    /// seconds when `i2c-1` is blocked.
    fn backlight_writer() -> &'static crate::watch::Latest<u32> {
        BACKLIGHT.get_or_init(|| {
            crate::watch::Latest::spawn(
                "backlight",
                ensure_m5ioe1_backlight_off_level,
                |level: u32| {
                    if let Some(dir) = backlight_dir() {
                        write_backlight_now(&dir, level);
                    }
                },
            )
        })
    }

    fn backlight_wanted() -> Option<u32> {
        BACKLIGHT.get()?.pending()
    }

    /// The panel's level, or the one on its way to it. The driver keeps it in memory, so
    /// this does not touch the bus.
    fn backlight_level(dir: &Path) -> Option<u32> {
        backlight_wanted()
            .or_else(|| std::fs::read_to_string(dir.join("brightness")).ok()?.trim().parse().ok())
    }

    pub fn backlight_percent() -> Option<u8> {
        let dir = backlight_dir()?;
        let cur = backlight_level(&dir)?;
        let max: u32 = std::fs::read_to_string(dir.join("max_brightness"))
            .ok()?
            .trim()
            .parse()
            .ok()
            .filter(|&m| m > 0)?;
        let effective = if cur == 0 || dimmed() {
            load_saved_backlight().unwrap_or_else(|| (60 * max + 50) / 100)
        } else {
            persist_saved_backlight(cur);
            cur
        };
        Some(((effective * 100 + max / 2) / max).clamp(5, 100) as u8)
    }

    pub fn backlight_status() -> String {
        match backlight_percent() {
            Some(pct) => format!("< {pct}% >"),
            None => String::new(),
        }
    }

    pub fn backlight_ends() -> (bool, bool) {
        match backlight_percent() {
            Some(pct) => (pct <= 10, pct >= 100),
            None => (false, false),
        }
    }

    fn saved_bl_path() -> PathBuf {
        crate::xdg::czctl_runtime_dir().join("saved-backlight")
    }

    fn persist_saved_backlight(raw_val: u32) {
        if let Ok(mut g) = saved_backlight_raw().lock() {
            *g = Some(raw_val);
        }
        let _ = std::fs::write(saved_bl_path(), format!("{raw_val}\n"));
    }

    /// In the `config.json` of the M5 Launcher, which sets the panel to it at each start,
    /// and to 100 without one.
    const BRIGHTNESS: &str = "brightness";

    fn save_backlight(percent: u32) {
        let config = cz_config_json_in(&crate::xdg::config_dir());
        if let Err(e) = write_config_json_atomic(&config, BRIGHTNESS, percent) {
            eprintln!("display        brightness not saved: {e}");
        }
    }

    /// Off the main loop, as the write waits for the card.
    fn save_backlight_soon(percent: u8) {
        static SAVES: OnceLock<crate::watch::Latest<u32>> = OnceLock::new();
        SAVES
            .get_or_init(|| crate::watch::Latest::spawn("backlight-save", || {}, save_backlight))
            .set(percent.into());
    }

    /// Before the M5 Launcher, so that it keeps the level, and after, as it can change it.
    pub fn save_current_backlight() {
        if let Some(percent) = backlight_percent() {
            save_backlight(percent.into());
        }
    }

    pub(super) fn backlight_choice(percent: u32, max: u32) -> Option<u32> {
        (1..=100).contains(&percent).then(|| ((percent * max + 50) / 100).max(1))
    }

    /// Only at the first start after a boot, when udev has set a level of its own and the
    /// runtime directory has none yet.
    pub fn restore_saved_backlight() -> bool {
        if load_saved_backlight().is_some() {
            return false;
        }
        let Some(dir) = backlight_dir() else { return false };
        let Some(max) = std::fs::read_to_string(dir.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&m| m > 0)
        else {
            return false;
        };
        let config = cz_config_json_in(&crate::xdg::config_dir());
        let Some(level) = std::fs::read_to_string(config)
            .ok()
            .and_then(|json| config_number(&json, BRIGHTNESS))
            .and_then(|percent| backlight_choice(percent, max))
        else {
            return false;
        };
        persist_saved_backlight(level);
        write_backlight_raw(&dir, level);
        true
    }

    fn load_saved_backlight() -> Option<u32> {
        if let Some(v) = saved_backlight_raw().lock().ok().and_then(|g| *g) {
            return Some(v);
        }
        std::fs::read_to_string(saved_bl_path())
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&v| v > 0)
    }

    /// The brightness of a panel dimmed for an app, in percent.
    const DIM_PERCENT: u32 = 8;

    /// Names a dimmed panel on disk, so a shell that was killed restores it when it
    /// starts again and does not take the dim level for the user's.
    fn dim_path() -> PathBuf {
        crate::xdg::czctl_runtime_dir().join("backlight-dimmed")
    }

    fn dim_flag() -> &'static AtomicBool {
        static DIMMED: OnceLock<AtomicBool> = OnceLock::new();
        DIMMED.get_or_init(|| AtomicBool::new(dim_path().exists()))
    }

    fn dimmed() -> bool {
        dim_flag().load(Ordering::Relaxed)
    }

    /// What the panel gets for the level `user`, which is never made brighter.
    pub(super) fn shown_level(user: u32, max: u32, dimmed: bool) -> u32 {
        if dimmed {
            user.min((DIM_PERCENT * max + 50) / 100).max(1)
        } else {
            user
        }
    }

    /// Hold the panel dim, or give it the user's level back. A dark panel stays dark.
    pub fn dim_backlight(on: bool) {
        if dimmed() == on {
            return;
        }
        let Some(user) = backlight_percent() else { return };
        if on {
            let _ = std::fs::write(dim_path(), "");
        }
        dim_flag().store(on, Ordering::Relaxed);
        if !backlight_is_off() {
            let Some(dir) = backlight_dir() else { return };
            let max = std::fs::read_to_string(dir.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(100);
            let level = load_saved_backlight().unwrap_or(u32::from(user) * max / 100);
            write_backlight_raw(&dir, level);
        }
        if !on {
            let _ = std::fs::remove_file(dim_path());
        }
    }

    /// Show the user's level `raw_val`, or turn the panel off with 0. Does not wait for
    /// the write.
    fn write_backlight_raw(dir: &Path, raw_val: u32) {
        let max = std::fs::read_to_string(dir.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(100);
        let raw_val = if raw_val == 0 { 0 } else { shown_level(raw_val, max, dimmed()) };
        backlight_writer().set(raw_val);
    }

    fn write_backlight_now(dir: &Path, raw_val: u32) {
        ensure_m5ioe1_backlight_off_level();
        if raw_val > 0 {
            let bl_power = dir.join("bl_power");
            if std::fs::read_to_string(&bl_power).ok().is_some_and(|s| s.trim() != "0") {
                let _ = std::fs::write(&bl_power, "0");
            }
        }
        let _ = std::fs::write(dir.join("brightness"), raw_val.to_string());
    }

    // ── M5IOE1 line 9 (`PYG10_BL_PWM`) off-state polarity fix ─────────────────
    //
    // The gpiochip counts its lines from 0, and the chip its pins from 1, so line 9 is pin
    // `PYG10_BL_PWM` of the M5IOE1 I2C co-processor (`0x4f`). On CardputerZero v5, the ST7789v3
    // PWM backlight (`PWM3`) uses it. When `brightness == 0`, `pwm_bl_m5stack`
    // disables PWM (`state.enabled = false`), causing `m5ioe1` to clear `M5IOE1_PWM_EN_BIT`
    // and fall back to the GPIO register state of the same pin. At power-on reset the pin
    // floats/pulls HIGH (100% full brightness!). Driving `m5ioe1` GPIO line 9 output-low
    // once latches `GPIO_M_H` / `GPIO_O_H` to `0V` so `brightness == 0` blanks the panel.

    const GPIO_V2_LINES_MAX: usize = 64;
    const GPIO_V2_LINE_NUM_ATTRS_MAX: usize = 10;
    const GPIO_V2_LINE_FLAG_OUTPUT: u64 = 1 << 3;
    const GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES: u32 = 2;
    const M5IOE1_BACKLIGHT_LINE: u32 = 9;

    #[repr(C)]
    struct GpioChipInfo {
        name: [u8; 32],
        label: [u8; 32],
        lines: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct GpioLineAttribute {
        id: u32,
        padding: u32,
        value: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct GpioConfigAttribute {
        attr: GpioLineAttribute,
        mask: u64,
    }

    #[repr(C)]
    struct GpioLineConfig {
        flags: u64,
        num_attrs: u32,
        padding: [u32; 5],
        attrs: [GpioConfigAttribute; GPIO_V2_LINE_NUM_ATTRS_MAX],
    }

    #[repr(C)]
    struct GpioLineRequest {
        offsets: [u32; GPIO_V2_LINES_MAX],
        consumer: [u8; 32],
        config: GpioLineConfig,
        num_lines: u32,
        event_buffer_size: u32,
        padding: [u32; 5],
        fd: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct GpioLineValues {
        bits: u64,
        mask: u64,
    }

    const fn gpio_ior(nr: u64, size: usize) -> u64 {
        (2 << 30) | ((size as u64) << 16) | (0xB4 << 8) | nr
    }
    const fn gpio_iowr(nr: u64, size: usize) -> u64 {
        (3 << 30) | ((size as u64) << 16) | (0xB4 << 8) | nr
    }
    pub(super) const GPIO_GET_CHIPINFO_IOCTL: u64 =
        gpio_ior(0x01, std::mem::size_of::<GpioChipInfo>());
    pub(super) const GPIO_V2_GET_LINE_IOCTL: u64 =
        gpio_iowr(0x07, std::mem::size_of::<GpioLineRequest>());
    pub(super) const GPIO_V2_LINE_SET_VALUES_IOCTL: u64 =
        gpio_iowr(0x0F, std::mem::size_of::<GpioLineValues>());

    #[cfg(target_os = "linux")]
    fn ensure_m5ioe1_backlight_off_level() {
        use std::os::fd::AsRawFd;

        static DONE: AtomicBool = AtomicBool::new(false);
        if DONE.load(Ordering::Relaxed) {
            return;
        }
        let Ok(entries) = std::fs::read_dir("/dev") else { return };
        for entry in entries.flatten() {
            let fname = entry.file_name();
            if !fname.to_string_lossy().starts_with("gpiochip") {
                continue;
            }
            let Ok(chip) = std::fs::File::open(entry.path()) else { continue };
            let mut info = GpioChipInfo { name: [0; 32], label: [0; 32], lines: 0 };
            // SAFETY: `GpioChipInfo` matches `<linux/gpio.h>` `struct gpiochip_info` (68 bytes).
            if unsafe { libc::ioctl(chip.as_raw_fd(), GPIO_GET_CHIPINFO_IOCTL as _, &mut info) } < 0
            {
                continue;
            }
            let lbl_end = info.label.iter().position(|&b| b == 0).unwrap_or(info.label.len());
            if &info.label[..lbl_end] != b"m5ioe1" {
                continue;
            }
            let mut consumer = [0u8; 32];
            consumer[..12].copy_from_slice(b"czctl-bl-off");
            let mut attrs: [GpioConfigAttribute; GPIO_V2_LINE_NUM_ATTRS_MAX] = Default::default();
            attrs[0] = GpioConfigAttribute {
                attr: GpioLineAttribute {
                    id: GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES,
                    padding: 0,
                    value: 0,
                },
                mask: 1,
            };
            let mut offsets = [0u32; GPIO_V2_LINES_MAX];
            offsets[0] = M5IOE1_BACKLIGHT_LINE;
            let mut req = GpioLineRequest {
                offsets,
                consumer,
                config: GpioLineConfig {
                    flags: GPIO_V2_LINE_FLAG_OUTPUT,
                    num_attrs: 1,
                    padding: [0; 5],
                    attrs,
                },
                num_lines: 1,
                event_buffer_size: 0,
                padding: [0; 5],
                fd: -1,
            };
            // SAFETY: `GpioLineRequest` matches `<linux/gpio.h>` `struct gpio_v2_line_request` (592 bytes).
            if unsafe { libc::ioctl(chip.as_raw_fd(), GPIO_V2_GET_LINE_IOCTL as _, &mut req) } == 0
                && req.fd >= 0
            {
                let mut vals = GpioLineValues { bits: 0, mask: 1 };
                // SAFETY: `req.fd` is a valid GPIO v2 line handle returned by the kernel.
                let _ =
                    unsafe { libc::ioctl(req.fd, GPIO_V2_LINE_SET_VALUES_IOCTL as _, &mut vals) };
                unsafe {
                    libc::close(req.fd);
                }
                DONE.store(true, Ordering::Relaxed);
            }
            break;
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn ensure_m5ioe1_backlight_off_level() {}

    pub fn step_backlight(up: bool) -> bool {
        let Some(dir) = backlight_dir() else { return false };
        let Some(cur_pct) = backlight_percent() else { return false };
        let Ok(max_txt) = std::fs::read_to_string(dir.join("max_brightness")) else { return false };
        let Ok(max) = max_txt.trim().parse::<u32>() else { return false };
        if max == 0 {
            return false;
        }
        const BL_STEPS: [u8; 10] = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100];
        let next_pct = if up {
            BL_STEPS.into_iter().find(|&p| p > cur_pct).unwrap_or(100)
        } else {
            BL_STEPS.into_iter().rev().find(|&p| p < cur_pct).unwrap_or(10)
        };
        if next_pct == cur_pct {
            return false;
        }
        let raw_val = ((u32::from(next_pct) * max + 50) / 100).clamp(1, max);
        persist_saved_backlight(raw_val);
        save_backlight_soon(next_pct);
        write_backlight_raw(&dir, raw_val);
        true
    }

    pub fn cycle_backlight() -> bool {
        let Some(dir) = backlight_dir() else { return false };
        let Some(cur_pct) = backlight_percent() else { return false };
        let Ok(max_txt) = std::fs::read_to_string(dir.join("max_brightness")) else { return false };
        let Ok(max) = max_txt.trim().parse::<u32>() else { return false };
        if max == 0 {
            return false;
        }
        const CYCLE: [u8; 5] = [20, 40, 60, 80, 100];
        let next_pct = CYCLE.into_iter().find(|&p| p > cur_pct + 5).unwrap_or(CYCLE[0]);
        let raw_val = ((u32::from(next_pct) * max + 50) / 100).clamp(1, max);
        persist_saved_backlight(raw_val);
        save_backlight_soon(next_pct);
        write_backlight_raw(&dir, raw_val);
        true
    }

    /// Whether the ST7789v3 PWM backlight is currently turned off (`brightness == 0`
    /// or `bl_power != 0`). Returns `false` when no sysfs backlight node exists.
    pub fn backlight_is_off() -> bool {
        if let Some(level) = backlight_wanted() {
            return level == 0;
        }
        let Some(dir) = backlight_dir() else { return false };
        let Ok(cur_txt) = std::fs::read_to_string(dir.join("brightness")) else { return false };
        let cur = cur_txt.trim().parse::<u32>().unwrap_or(0);
        if cur == 0 {
            return true;
        }
        std::fs::read_to_string(dir.join("bl_power")).ok().is_some_and(|s| s.trim() != "0")
    }

    /// Turn off the ST7789v3 PWM backlight (`brightness = 0`), remembering the working level
    /// both in memory and in `$XDG_RUNTIME_DIR/czctl/saved-backlight` across service/OTA restarts.
    pub fn sleep_backlight() -> bool {
        let Some(dir) = backlight_dir() else { return false };
        let Some(cur) = backlight_level(&dir) else { return false };
        if cur > 0 {
            if !dimmed() {
                persist_saved_backlight(cur);
            }
            write_backlight_raw(&dir, 0);
        }
        true
    }

    /// Restore the ST7789v3 PWM backlight after sleep, screen lock, or service restart.
    pub fn wake_backlight() -> bool {
        let Some(dir) = backlight_dir() else { return false };
        backlight_writer(); // its thread sets the off level once
        let Some(cur) = backlight_level(&dir) else { return false };
        if !backlight_is_off() {
            return false;
        }
        let max = std::fs::read_to_string(dir.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&m| m > 0)
            .unwrap_or(100);
        let restore = if cur > 0 {
            cur
        } else {
            load_saved_backlight().unwrap_or_else(|| (60 * max + 50) / 100).clamp(1, max)
        };
        write_backlight_raw(&dir, restore);
        true
    }

    // ── LCD Idle Timeout (`dark_time` synced with M5 CardputerZero config.json) ──

    pub const TIMEOUT_STEPS: [u32; 7] = [0, 10, 30, 60, 120, 300, 600];
    /// The M5 Launcher reads any other `dark_time` as 30 s.
    const LAUNCHER_TIMEOUTS: [u32; 5] = [0, 10, 30, 60, 300];
    const LCD_TIMEOUT_PREF: &str = "lcd_timeout";
    const FALLBACK_TIMEOUT_FILE: &str = "/var/lib/flipctl/lcd-timeout";

    fn cz_config_json_in(base: &Path) -> PathBuf {
        base.join("cardputerzero/config.json")
    }

    const DARK_TIME: &str = "dark_time";

    pub fn config_number(json: &str, key: &str) -> Option<u32> {
        let key = format!("\"{key}\"");
        let after_key = &json[json.find(&key)? + key.len()..];
        let colon = after_key.find(':')?;
        let val_part = after_key[colon + 1..].trim_start();
        let digits: String = val_part.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u32>().ok()
    }

    pub fn with_config_number(json: &str, key: &str, value: u32) -> String {
        let quoted = format!("\"{key}\"");
        if let Some(key_pos) = json.find(&quoted) {
            let after_key = &json[key_pos + quoted.len()..];
            if let Some(colon_rel) = after_key.find(':') {
                let val_start = key_pos + quoted.len() + colon_rel + 1;
                let rest = &json[val_start..];
                let ws_len = rest.len() - rest.trim_start().len();
                let num_start = val_start + ws_len;
                let num_len = json[num_start..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .map(char::len_utf8)
                    .sum::<usize>();
                if num_len > 0 {
                    let mut out = String::with_capacity(json.len() + 8);
                    out.push_str(&json[..num_start]);
                    out.push_str(&value.to_string());
                    out.push_str(&json[num_start + num_len..]);
                    return out;
                }
            }
        }
        let trimmed = json.trim_end();
        if let Some(without_brace) = trimmed.strip_suffix('}') {
            let body = without_brace.trim_end();
            let sep = if body.ends_with('{') { "\n" } else { ",\n" };
            format!("{body}{sep}  \"{key}\": {value}\n}}\n")
        } else {
            format!("{{\n  \"{key}\": {value}\n}}\n")
        }
    }

    fn nearest_timeout(steps: &[u32], secs: u32) -> u32 {
        if secs == 0 {
            return 0;
        }
        steps.iter().copied().filter(|&s| s > 0).min_by_key(|s| s.abs_diff(secs)).unwrap_or(secs)
    }

    /// Our timeout, and the `dark_time` that stands for it. A different `dark_time` later
    /// was set in the launcher.
    pub(super) type LcdTimeout = (u32, Option<u32>);

    pub(super) fn with_dark_time(secs: u32) -> LcdTimeout {
        (secs, Some(nearest_timeout(&LAUNCHER_TIMEOUTS, secs)))
    }

    fn parse_lcd_timeout(text: &str) -> Option<LcdTimeout> {
        let mut numbers = text.split_whitespace().map_while(|w| w.parse::<u32>().ok());
        Some((nearest_timeout(&TIMEOUT_STEPS, numbers.next()?), numbers.next()))
    }

    /// The timeout in use, and whether it must be saved.
    pub(super) fn load_lcd_timeout_in(base: &Path, fallback: &Path) -> (LcdTimeout, bool) {
        let ours = crate::xdg::read_pref_in(base, LCD_TIMEOUT_PREF)
            .and_then(|text| parse_lcd_timeout(&text));
        let dark_time = std::fs::read_to_string(cz_config_json_in(base))
            .ok()
            .and_then(|s| config_number(&s, DARK_TIME));
        match (ours, dark_time) {
            (Some(ours), None) => (ours, false),
            (Some(ours), Some(d)) if ours.1 == Some(d) => (ours, false),
            // An older version gave the launcher our own steps.
            (None, Some(d)) if TIMEOUT_STEPS.contains(&d) => (with_dark_time(d), true),
            // Set in the launcher, and never rounded there: it may know steps that we do not.
            (_, Some(d)) => ((nearest_timeout(&TIMEOUT_STEPS, d), Some(d)), true),
            (None, None) => {
                let saved = std::fs::read_to_string(fallback).ok();
                let secs = saved.and_then(|text| parse_lcd_timeout(&text)).map_or(120, |t| t.0);
                ((secs, None), true)
            }
        }
    }

    pub(super) fn save_lcd_timeout_in(base: &Path, timeout: LcdTimeout) -> std::io::Result<()> {
        let (secs, dark_time) = timeout;
        let Some(dark_time) = dark_time else {
            return crate::xdg::write_pref_in(base, LCD_TIMEOUT_PREF, &format!("{secs}\n"));
        };
        crate::xdg::write_pref_in(base, LCD_TIMEOUT_PREF, &format!("{secs} {dark_time}\n"))?;
        write_config_json_atomic(&cz_config_json_in(base), DARK_TIME, dark_time)
    }

    fn timeout_cache() -> &'static Mutex<LcdTimeout> {
        static TIMEOUT: OnceLock<Mutex<LcdTimeout>> = OnceLock::new();
        TIMEOUT.get_or_init(|| {
            let base = crate::xdg::config_dir();
            Mutex::new(load_lcd_timeout_in(&base, Path::new(FALLBACK_TIMEOUT_FILE)).0)
        })
    }

    /// While one is under way, the files are older than the choice.
    static TIMEOUT_SAVES: AtomicU64 = AtomicU64::new(0);
    static TIMEOUT_SAVE_FAILED: AtomicBool = AtomicBool::new(false);

    pub fn reload_lcd_timeout() {
        if TIMEOUT_SAVES.load(Ordering::Acquire) > 0 {
            return;
        }
        let base = crate::xdg::config_dir();
        let (timeout, save) = load_lcd_timeout_in(&base, Path::new(FALLBACK_TIMEOUT_FILE));
        // A failed save changes the watched folder too, and would come back here for ever.
        if save && !TIMEOUT_SAVE_FAILED.load(Ordering::Relaxed) {
            persist_lcd_timeout(timeout);
        } else if let Ok(mut g) = timeout_cache().lock() {
            *g = timeout;
        }
    }

    pub fn lcd_timeout_secs() -> u32 {
        timeout_cache().lock().map(|g| g.0).unwrap_or(120)
    }

    pub fn format_timeout(secs: u32) -> &'static str {
        match secs {
            0 => "Never",
            1..=15 => "10s",
            16..=45 => "30s",
            46..=90 => "1m",
            91..=200 => "2m",
            201..=450 => "5m",
            _ => "10m",
        }
    }

    pub fn lcd_timeout_status() -> String {
        format!("< {} >", format_timeout(lcd_timeout_secs()))
    }

    pub fn lcd_timeout_ends() -> (bool, bool) {
        let s = lcd_timeout_secs();
        (s == 0, s >= 600)
    }

    pub(super) fn write_text_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
        use std::io::Write;
        let parent = path.parent().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory")
        })?;
        std::fs::create_dir_all(parent)?;
        let existing_perms = std::fs::metadata(path).ok().map(|m| m.permissions());

        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("config.json");
        let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

        let write_res = (|| -> std::io::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o644);
            }
            let mut file = opts.open(&tmp_path)?;
            if let Some(perms) = existing_perms {
                let _ = file.set_permissions(perms);
            }
            file.write_all(contents.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_res.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        } else if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        write_res
    }

    pub(super) fn write_config_json_atomic(
        cfg_path: &Path,
        key: &str,
        value: u32,
    ) -> std::io::Result<()> {
        static WRITE_LOCK: Mutex<()> = Mutex::new(());
        let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let existing = match std::fs::read_to_string(cfg_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let updated = with_config_number(&existing, key, value);
        if updated == existing {
            return Ok(());
        }
        write_text_atomic(cfg_path, &updated)
    }

    fn persist_lcd_timeout(timeout: LcdTimeout) {
        if let Ok(mut g) = timeout_cache().lock() {
            *g = timeout;
        }
        TIMEOUT_SAVES.fetch_add(1, Ordering::AcqRel);
        thread::spawn(move || {
            static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
            let guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let latest = *timeout_cache().lock().unwrap_or_else(|e| e.into_inner());
            let saved = save_lcd_timeout_in(&crate::xdg::config_dir(), latest);
            TIMEOUT_SAVE_FAILED.store(saved.is_err(), Ordering::Relaxed);
            if saved.is_err() {
                let _ =
                    write_text_atomic(Path::new(FALLBACK_TIMEOUT_FILE), &format!("{}\n", latest.0));
            }
            drop(guard);
            TIMEOUT_SAVES.fetch_sub(1, Ordering::AcqRel);
        });
    }

    pub fn step_lcd_timeout(up: bool) -> bool {
        let cur = lcd_timeout_secs();
        let next = if up {
            TIMEOUT_STEPS.into_iter().find(|&s| s > cur).unwrap_or(600)
        } else {
            TIMEOUT_STEPS.into_iter().rev().find(|&s| s < cur).unwrap_or(0)
        };
        if next == cur {
            return false;
        }
        persist_lcd_timeout(with_dark_time(next));
        true
    }

    pub fn cycle_lcd_timeout() -> bool {
        let cur = lcd_timeout_secs();
        let idx = TIMEOUT_STEPS.iter().position(|&s| s == cur).unwrap_or(0);
        let next = TIMEOUT_STEPS[(idx + 1) % TIMEOUT_STEPS.len()];
        persist_lcd_timeout(with_dark_time(next));
        true
    }

    /// How long a row waits for the next key press before its helper starts.
    const SETTLE: std::time::Duration = std::time::Duration::from_millis(350);

    /// The value of a row that a slow root helper sets. One helper runs at a time, and of
    /// the values asked for meanwhile, only the last one gets a run.
    pub(crate) struct Latest<T>(Mutex<Asked<T>>);

    struct Asked<T> {
        value: Option<T>,
        /// Counts the changes of `value`.
        change: u32,
        running: bool,
    }

    impl<T: Clone + Send + 'static> Latest<T> {
        pub(crate) const fn new() -> Self {
            Self(Mutex::new(Asked { value: None, change: 0, running: false }))
        }

        fn asked(&self) -> std::sync::MutexGuard<'_, Asked<T>> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// What was asked for, until it is set.
        pub(crate) fn pending(&self) -> Option<T> {
            self.asked().value.clone()
        }

        pub(crate) fn ask(
            &'static self,
            value: T,
            settle: std::time::Duration,
            run: impl Fn(T) + Send + 'static,
        ) {
            let mut asked = self.asked();
            asked.value = Some(value);
            asked.change += 1;
            if std::mem::replace(&mut asked.running, true) {
                return;
            }
            drop(asked);
            thread::spawn(move || loop {
                let change = self.asked().change;
                thread::sleep(settle);
                let value = {
                    let asked = self.asked();
                    if asked.change != change {
                        continue;
                    }
                    asked.value.clone()
                };
                value.into_iter().for_each(&run);
                let mut asked = self.asked();
                if asked.change == change {
                    asked.value = None;
                    asked.running = false;
                    return;
                }
            });
        }
    }

    const GADGET_MODES: [&str; 5] = ["off", "net", "hid", "combo", "mtp"];

    static GADGET: Latest<&'static str> = Latest::new();

    pub fn usb_gadget_mode() -> &'static str {
        if let Some(mode) = GADGET.pending() {
            return mode;
        }
        let cfg = Path::new("/sys/kernel/config/usb_gadget/kali_cz/configs/c.1");
        if !cfg.exists() {
            // Also check legacy cz-usb-gadget directory.
            let legacy = Path::new("/sys/kernel/config/usb_gadget/cz_kali/configs/c.1");
            if !legacy.exists() {
                return "off";
            }
            return detect_gadget_dir(legacy);
        }
        detect_gadget_dir(cfg)
    }

    pub(crate) fn detect_gadget_dir(cfg: &Path) -> &'static str {
        let mut disk = None;
        let mut has_net = false;
        let mut has_hid = false;
        let mut has_mtp = false;
        if let Ok(entries) = std::fs::read_dir(cfg) {
            for e in entries.flatten() {
                let s = e.file_name();
                let name = s.to_string_lossy();
                if name.starts_with("ncm.")
                    || name.starts_with("ecm.")
                    || name.starts_with("rndis.")
                {
                    has_net = true;
                } else if name.starts_with("hid.") {
                    has_hid = true;
                } else if name.starts_with("ffs.") || name.starts_with("acm.") {
                    has_mtp = true;
                } else if name.starts_with("mass_storage.") {
                    // The computer can write to the loot drive, but not to an image.
                    let ro = std::fs::read_to_string(e.path().join("lun.0/ro"));
                    let writable = ro.is_ok_and(|ro| ro.trim() == "0");
                    disk = Some(if writable { "loot" } else { "iso" });
                }
            }
        }
        if let Some(disk) = disk {
            return disk;
        }
        match (has_net, has_hid, has_mtp) {
            (_, _, true) => "mtp",
            (true, true, false) => "combo",
            (false, true, false) => "hid",
            (true, false, false) => "net",
            _ => "off",
        }
    }

    pub fn usb_gadget_status() -> String {
        format!("< {} >", usb_gadget_mode().to_uppercase())
    }

    /// True when a USB Ethernet gadget function (`ncm`/`ecm`/`rndis`, `10.55.0.1`) is active.
    pub fn usb_gadget_has_net() -> bool {
        !matches!(usb_gadget_mode(), "off" | "hid")
    }

    fn gadget_tool() -> Option<PathBuf> {
        crate::xdg::cz_bin("cz-flipper-gadget").or_else(|| crate::xdg::cz_bin("cz-usb-gadget"))
    }

    /// Enable USB Ethernet gadget (`net`, or `combo` if HID was active) so `10.55.0.1` comes up.
    pub fn enable_usb_gadget_net() -> bool {
        let cur = usb_gadget_mode();
        let mode: &'static str = if cur == "hid" { "combo" } else { "net" };
        set_gadget(mode, std::time::Duration::ZERO)
    }

    fn set_gadget(mode: &'static str, settle: std::time::Duration) -> bool {
        let Some(tool) = gadget_tool() else {
            return false;
        };
        GADGET.ask(mode, settle, move |mode| {
            let _ = Command::new("sudo").arg("-n").arg(&tool).arg(mode).status();
        });
        true
    }

    /// The disk modes are only entered with a disk, in the USB Arsenal: from there, a step
    /// goes to one of the ends.
    pub(crate) fn next_gadget(cur: &str, forward: bool) -> &'static str {
        let n = GADGET_MODES.len();
        let next = match (GADGET_MODES.iter().position(|&m| m == cur), forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        GADGET_MODES[next]
    }

    pub fn step_usb_gadget(forward: bool) -> bool {
        set_gadget(next_gadget(usb_gadget_mode(), forward), SETTLE)
    }

    const HDMI_MODES: [&str; 3] = ["auto", "always", "off"];

    static HDMI: Latest<&'static str> = Latest::new();

    pub fn hdmi_mode() -> &'static str {
        if let Some(mode) = HDMI.pending() {
            return mode;
        }
        let text = std::fs::read_to_string("/etc/default/cz-hdmi-desktop").unwrap_or_default();
        match cz_hub::conf::get(&text, "HDMI_DESKTOP_MODE") {
            Some("always") => "always",
            Some("off") => "off",
            _ => "auto",
        }
    }

    pub fn hdmi_status() -> String {
        match hdmi_mode() {
            "always" => "< Always >",
            "off" => "< OFF >",
            _ => "< Auto >",
        }
        .into()
    }

    pub fn step_hdmi_mode(forward: bool) -> bool {
        let Some(tool) = crate::xdg::cz_bin("cz-hdmi-hotplug") else {
            return false;
        };
        let cur = hdmi_mode();
        let idx = HDMI_MODES.iter().position(|&m| m == cur).unwrap_or(0);
        let next = if forward {
            (idx + 1) % HDMI_MODES.len()
        } else {
            (idx + HDMI_MODES.len() - 1) % HDMI_MODES.len()
        };
        HDMI.ask(HDMI_MODES[next], SETTLE, move |mode| {
            let _ = Command::new("sudo").arg("-n").arg(&tool).arg(mode).status();
        });
        true
    }

    // ── External keyboard layout (`/etc/default/keyboard`, `cz-keyboard-layout`) ──

    /// The common layouts the Settings row cycles through: `(XKB layout, name shown)`.
    pub const KBD_LAYOUTS: [(&str, &str); 8] = [
        ("us", "US"),
        ("gb", "UK"),
        ("de", "German"),
        ("fr", "French"),
        ("es", "Spanish"),
        ("it", "Italian"),
        ("se", "Swedish"),
        ("jp", "Japanese"),
    ];

    /// The picker `More...` opens: searches every layout and variant in a terminal.
    pub const KBD_PICKER: (&str, &[&str]) =
        ("/usr/bin/cz-flipper-term", &["/usr/bin/cz-keyboard-layout", "guided"]);

    /// The last layout set from the picker that is not a common one, kept as an item
    /// of its own until the picker sets another: `layout` or `layout(variant)`.
    const KBD_CUSTOM_PREF: &str = "kbd_layout_custom";

    /// `(layout, variant)`; the variant is empty for the layout itself.
    pub(crate) type KbdLayout = (String, String);

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum KbdItem {
        Layout(KbdLayout),
        More,
    }

    static KBD: Latest<KbdLayout> = Latest::new();

    /// The row rests on `More...`: nothing is applied until it is opened.
    static KBD_ON_MORE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    pub fn kbd_on_more() -> bool {
        KBD_ON_MORE.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Back to showing the layout, as when the picker opens: whatever it saves, or
    /// nothing if it is left, is what the row shows next.
    pub fn kbd_leave_more() {
        KBD_ON_MORE.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    fn is_common(layout: &KbdLayout) -> bool {
        layout.1.is_empty() && KBD_LAYOUTS.iter().any(|(code, _)| *code == layout.0)
    }

    pub(crate) fn parse_kbd_custom(text: &str) -> Option<KbdLayout> {
        let text = text.trim();
        let (layout, variant) = match text.split_once('(') {
            Some((l, v)) => (l, v.strip_suffix(')')?),
            None => (text, ""),
        };
        let ok = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        (!layout.is_empty() && ok(layout) && ok(variant))
            .then(|| (layout.to_string(), variant.to_string()))
            .filter(|l| !is_common(l))
    }

    fn kbd_custom() -> Option<KbdLayout> {
        crate::xdg::read_pref(KBD_CUSTOM_PREF).and_then(|t| parse_kbd_custom(&t))
    }

    /// The layout as set, or as just asked for while the helper writes it. One that
    /// is not common becomes the custom item.
    fn kbd_layout() -> KbdLayout {
        if let Some(layout) = KBD.pending() {
            return layout;
        }
        let names = crate::xkb::Names::system();
        let current = (names.layout, names.variant);
        if !is_common(&current) && kbd_custom().as_ref() != Some(&current) {
            let text = if current.1.is_empty() {
                format!("{}\n", current.0)
            } else {
                format!("{}({})\n", current.0, current.1)
            };
            let _ = crate::xdg::write_pref(KBD_CUSTOM_PREF, &text);
        }
        current
    }

    pub(crate) fn kbd_items(custom: Option<KbdLayout>) -> Vec<KbdItem> {
        let mut items: Vec<KbdItem> = KBD_LAYOUTS
            .iter()
            .map(|(code, _)| KbdItem::Layout((code.to_string(), String::new())))
            .collect();
        items.extend(custom.filter(|c| !is_common(c)).map(KbdItem::Layout));
        items.push(KbdItem::More);
        items
    }

    pub(crate) fn kbd_label(item: &KbdItem) -> String {
        match item {
            KbdItem::More => "More...".into(),
            KbdItem::Layout((layout, variant)) => {
                match KBD_LAYOUTS.iter().find(|(code, _)| code == layout) {
                    Some((_, name)) if variant.is_empty() => (*name).to_string(),
                    _ if variant.is_empty() => layout.clone(),
                    _ => format!("{layout} ({variant})"),
                }
            }
        }
    }

    /// The item after (or before) `at`. A layout no longer among the items steps
    /// to an end.
    pub(crate) fn kbd_next(items: &[KbdItem], at: &KbdItem, forward: bool) -> KbdItem {
        let n = items.len();
        let next = match (items.iter().position(|i| i == at), forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        items[next].clone()
    }

    pub fn kbd_layout_status() -> String {
        let item = if kbd_on_more() { KbdItem::More } else { KbdItem::Layout(kbd_layout()) };
        format!("< {} >", kbd_label(&item))
    }

    pub fn step_kbd_layout(forward: bool) -> bool {
        let Some(tool) = crate::xdg::cz_bin("cz-keyboard-layout") else {
            return false;
        };
        let current = kbd_layout();
        let at = if kbd_on_more() { KbdItem::More } else { KbdItem::Layout(current) };
        let layout = match kbd_next(&kbd_items(kbd_custom()), &at, forward) {
            KbdItem::More => {
                KBD_ON_MORE.store(true, std::sync::atomic::Ordering::Relaxed);
                return true;
            }
            KbdItem::Layout(layout) => layout,
        };
        kbd_leave_more();
        KBD.ask(layout, SETTLE, move |layout| {
            let mut cmd = Command::new("sudo");
            cmd.arg("-n").arg(&tool).arg("set").arg(&layout.0);
            if !layout.1.is_empty() {
                cmd.arg(&layout.1);
            }
            let _ = cmd.status();
        });
        true
    }

    // ── Network posture (`cz-stealth`) & `:8899` Web KVM Policy ──

    /// How quiet the device is. Stealth hides it from the network, and Passive also
    /// keeps the apps from transmitting.
    #[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
    pub enum Posture {
        #[default]
        Off,
        Stealth,
        Passive,
    }

    impl Posture {
        pub const ALL: [Self; 3] = [Self::Off, Self::Stealth, Self::Passive];

        pub fn label(self) -> &'static str {
            match self {
                Self::Off => "OFF",
                Self::Stealth => "Stealth",
                Self::Passive => "Passive",
            }
        }

        /// The word that `cz-stealth` takes.
        fn arg(self) -> &'static str {
            match self {
                Self::Off => "off",
                Self::Stealth => "stealth",
                Self::Passive => "passive",
            }
        }

        /// `/etc/default/cz-stealth`, read as `cz-stealth` reads it: the last value of a
        /// key counts, and Passive is `PASSIVE_MODE=on` on top of `STEALTH_MODE=on`.
        pub fn parse(text: &str) -> Self {
            let get = |key: &str| cz_hub::conf::get(text, key).unwrap_or_default();
            match get("STEALTH_MODE") {
                "on" | "stealth" if get("PASSIVE_MODE") == "on" => Self::Passive,
                "on" | "stealth" => Self::Stealth,
                "passive" => Self::Passive,
                _ => Self::Off,
            }
        }
    }

    fn pending_posture() -> &'static Mutex<Option<(Posture, std::time::Instant)>> {
        static PENDING: Mutex<Option<(Posture, std::time::Instant)>> = Mutex::new(None);
        &PENDING
    }

    pub fn posture() -> Posture {
        if let Ok(mut guard) = pending_posture().lock() {
            if let Some((to, until)) = *guard {
                if std::time::Instant::now() < until {
                    return to;
                }
                *guard = None;
            }
        }
        std::fs::read_to_string("/etc/default/cz-stealth")
            .map_or(Posture::Off, |text| Posture::parse(&text))
    }

    /// The device hides from the network: in Stealth and in Passive.
    pub fn stealth_enabled() -> bool {
        posture() != Posture::Off
    }

    /// The apps do not transmit or probe: in Passive only.
    pub fn passive_enabled() -> bool {
        posture() == Posture::Passive
    }

    pub fn set_posture(to: Posture) -> bool {
        let Some(tool) = crate::xdg::cz_bin("cz-stealth") else {
            return false;
        };
        if let Ok(mut guard) = pending_posture().lock() {
            *guard = Some((to, std::time::Instant::now() + std::time::Duration::from_millis(2500)));
        }
        thread::spawn(move || {
            let _ = Command::new("sudo").arg("-n").arg(tool).arg(to.arg()).status();
        });
        true
    }

    #[derive(Copy, Clone, PartialEq, Eq, Debug)]
    pub enum WebKvmMode {
        Off,
        Usb,
        Lan,
    }

    impl WebKvmMode {
        pub const ALL: [Self; 3] = [Self::Off, Self::Usb, Self::Lan];

        pub fn as_str(self) -> &'static str {
            match self {
                Self::Off => "off",
                Self::Usb => "usb",
                Self::Lan => "lan",
            }
        }

        pub fn parse(s: &str) -> Self {
            match s.trim() {
                "usb" => Self::Usb,
                "lan" => Self::Lan,
                _ => Self::Off,
            }
        }
    }

    pub fn web_kvm_mode() -> WebKvmMode {
        crate::xdg::read_pref("web_kvm_mode")
            .map(|s| WebKvmMode::parse(&s))
            .unwrap_or(WebKvmMode::Off)
    }

    pub fn step_web_kvm_mode(forward: bool) -> WebKvmMode {
        let cur = web_kvm_mode();
        let idx = WebKvmMode::ALL.iter().position(|&m| m == cur).unwrap_or(0);
        let next_idx = if forward {
            (idx + 1) % WebKvmMode::ALL.len()
        } else {
            (idx + WebKvmMode::ALL.len() - 1) % WebKvmMode::ALL.len()
        };
        let next = WebKvmMode::ALL[next_idx];
        let _ = crate::xdg::write_pref("web_kvm_mode", &format!("{}\n", next.as_str()));
        if cur == WebKvmMode::Off && next != WebKvmMode::Off && web_kvm_pin_rotates() {
            // Turned on: a new PIN, so whoever saw the last one is locked out.
            let _ = new_web_kvm_pin();
        } else if next != WebKvmMode::Off {
            let _ = web_kvm_pin();
        }
        next
    }

    /// A PIN the Web KVM accepts: 6 to 12 digits.
    pub fn valid_web_kvm_pin(pin: &str) -> bool {
        (6..=12).contains(&pin.len()) && pin.chars().all(|c| c.is_ascii_digit())
    }

    /// The Web KVM PIN, made the first time it is asked for.
    pub fn web_kvm_pin() -> String {
        if let Some(existing) = crate::xdg::read_pref("remote_pin") {
            let trimmed = existing.trim();
            if valid_web_kvm_pin(trimmed) {
                return trimmed.to_string();
            }
        }
        new_web_kvm_pin()
    }

    /// A new random 6-digit PIN, saved in place of the last one.
    pub fn new_web_kvm_pin() -> String {
        use std::io::Read;
        let mut bytes = [0u8; 4];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = f.read_exact(&mut bytes);
        }
        let num = 100_000 + (u32::from_le_bytes(bytes) % 900_000);
        let pin = format!("{num:06}");
        let _ = crate::xdg::write_pref("remote_pin", &format!("{pin}\n"));
        pin
    }

    /// Keep a PIN you chose. Returns false, and changes nothing, for one that is
    /// not 6 to 12 digits.
    pub fn set_web_kvm_pin(pin: &str) -> bool {
        if !valid_web_kvm_pin(pin) {
            return false;
        }
        crate::xdg::write_pref("remote_pin", &format!("{pin}\n")).is_ok()
    }

    /// Whether turning the Web KVM on makes a new PIN. On unless turned off.
    pub fn web_kvm_pin_rotates() -> bool {
        crate::xdg::read_pref("remote_pin_rotate").is_none_or(|s| s.trim() != "off")
    }

    pub fn set_web_kvm_pin_rotates(on: bool) {
        let _ = crate::xdg::write_pref("remote_pin_rotate", if on { "on\n" } else { "off\n" });
    }

    /// The parent menu can show the connection without disclosing the PIN.
    pub fn web_kvm_status() -> &'static str {
        match web_kvm_mode() {
            WebKvmMode::Off => "OFF",
            WebKvmMode::Usb => "USB",
            WebKvmMode::Lan => match posture() {
                Posture::Off => "LAN",
                Posture::Stealth => "OFF (Stealth)",
                Posture::Passive => "OFF (Passive)",
            },
        }
    }

    // ── Net Sharing (`cz-share`): Ethernet to a Wi-Fi hotspot, or Wi-Fi to lan0 ──

    #[derive(Copy, Clone, PartialEq, Eq, Debug)]
    pub enum ShareMode {
        Off,
        /// A Wi-Fi hotspot that shares Ethernet, USB-C or a modem.
        Hotspot,
        /// DHCP and NAT on `lan0` that share the Wi-Fi.
        Lan,
    }

    impl ShareMode {
        pub const ALL: [Self; 3] = [Self::Off, Self::Hotspot, Self::Lan];

        /// `cz-share`'s word for it.
        pub fn arg(self) -> &'static str {
            match self {
                Self::Off => "off",
                Self::Hotspot => "hotspot",
                Self::Lan => "lan",
            }
        }

        pub fn label(self) -> &'static str {
            match self {
                Self::Off => "OFF",
                Self::Hotspot => "Hotspot",
                Self::Lan => "To LAN",
            }
        }

        /// The mode a step goes to. In Passive the hotspot is passed over: it
        /// would announce the device by name to everyone in range.
        pub(crate) fn next(self, forward: bool, passive: bool) -> Self {
            let n = Self::ALL.len();
            let step = if forward { 1 } else { n - 1 };
            let mut idx = (self as usize + step) % n;
            if passive && Self::ALL[idx] == Self::Hotspot {
                idx = (idx + step) % n;
            }
            Self::ALL[idx]
        }

        fn parse(s: &str) -> Option<Self> {
            Self::ALL.into_iter().find(|m| m.arg() == s)
        }
    }

    const SHARE_STATE: &str = "/run/cz-share/state";
    /// The devices on the shared side, as `cz-share` lists them: "address name" lines.
    pub const SHARE_CLIENTS: &str = "/run/cz-share/clients";

    /// `/run/cz-share/state`: what is shared, where, and why sharing last stopped.
    /// World-readable, and it holds no password.
    #[derive(Clone, Default, PartialEq, Eq, Debug)]
    pub struct ShareState {
        /// `off`, `hotspot`, `lan`, or `starting-` and the mode on the way.
        pub mode: String,
        pub iface: String,
        pub reason: String,
        pub ssid: String,
        pub addr: String,
    }

    impl ShareState {
        pub fn parse(text: &str) -> Self {
            let mut st = Self::default();
            for line in text.lines() {
                let Some((key, val)) = line.split_once('=') else { continue };
                let val = val.trim().to_string();
                match key.trim() {
                    "MODE" => st.mode = val,
                    "IFACE" => st.iface = val,
                    "REASON" => st.reason = val,
                    "SSID" => st.ssid = val,
                    "ADDR" => st.addr = val,
                    _ => {}
                }
            }
            st
        }

        pub fn read() -> Self {
            std::fs::read_to_string(SHARE_STATE).map(|t| Self::parse(&t)).unwrap_or_default()
        }

        /// The mode that is up.
        pub fn active(&self) -> Option<ShareMode> {
            ShareMode::parse(&self.mode).filter(|&m| m != ShareMode::Off)
        }

        /// The mode `cz-share` is starting.
        pub fn starting(&self) -> Option<ShareMode> {
            self.mode.strip_prefix("starting-").and_then(ShareMode::parse)
        }

        /// Why sharing stopped or was refused, short enough for the menu row.
        pub fn reason_short(&self) -> Option<&'static str> {
            Some(match self.reason.as_str() {
                "no-cable" => "No Cable",
                "dhcp-found" => "DHCP Found",
                "unplugged" => "Unplugged",
                "wifi-off" => "Wi-Fi OFF",
                "no-iface" => "No Port",
                "tunnel-failed" => "Tunnel Fail",
                "failed" => "Failed",
                "stopped" => "Stopped",
                _ => return None,
            })
        }

        /// Why sharing stopped or was refused, in full, for Sharing info.
        pub fn reason_long(&self) -> Option<String> {
            let port = if self.iface.is_empty() { "the port" } else { self.iface.as_str() };
            Some(match self.reason.as_str() {
                "no-cable" => format!("No cable on {port}. Plug in the device to share with."),
                "dhcp-found" => format!(
                    "{port} is on a network with its own DHCP server. Sharing there \
                     would disturb that network."
                ),
                "unplugged" => format!("The cable on {port} was unplugged."),
                "wifi-off" => "Wi-Fi is off. Turn off Airplane mode first.".into(),
                "no-iface" => format!("{port} was not found."),
                "tunnel-failed" => {
                    "The selected VPN/tunnel uplink failed to start. Direct sharing was refused to prevent leaks.".into()
                }
                "failed" => "NetworkManager could not start it.".into(),
                "stopped" => format!("The link on {port} went down."),
                _ => return None,
            })
        }
    }

    /// The live devices on the shared side, as "address name".
    pub fn share_clients() -> Vec<String> {
        std::fs::read_to_string(SHARE_CLIENTS)
            .map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            .unwrap_or_default()
    }

    /// The mode a step of the row asked for, and which step, while `cz-share` has yet
    /// to finish it.
    fn pending_share() -> &'static Mutex<Option<(ShareMode, u64)>> {
        static PENDING: OnceLock<Mutex<Option<(ShareMode, u64)>>> = OnceLock::new();
        PENDING.get_or_init(|| Mutex::new(None))
    }

    /// How long the row rests on a mode before `cz-share` runs: stepping past Hotspot
    /// on the way to To LAN must not start the hotspot.
    const SHARE_SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);

    /// The mode the row shows: the one asked for, until `cz-share` has finished it.
    pub fn share_mode_shown() -> ShareMode {
        if let Some((mode, _)) = pending_share().lock().ok().and_then(|g| *g) {
            return mode;
        }
        let st = ShareState::read();
        st.active().or(st.starting()).unwrap_or(ShareMode::Off)
    }

    pub fn share_status() -> String {
        let pending = pending_share().lock().ok().and_then(|g| *g).map(|(m, _)| m);
        let st = ShareState::read();
        share_label(pending, &st)
    }

    pub(crate) fn share_label(pending: Option<ShareMode>, st: &ShareState) -> String {
        match pending.or(st.starting()) {
            Some(ShareMode::Off) => return "< OFF >".into(),
            Some(mode) => return format!("< {}... >", mode.label()),
            None => {}
        }
        match (st.active(), st.reason_short()) {
            (Some(mode), _) => format!("< {} >", mode.label()),
            (None, Some(why)) => format!("< OFF ({why}) >"),
            (None, None) => "< OFF >".into(),
        }
    }

    /// Step the row. `cz-share` runs once the row has rested for [`SHARE_SETTLE`], and
    /// not at all when the mode chosen is the one already up. Passive leaves
    /// Hotspot out: see [`ShareMode::next`].
    pub fn step_share(forward: bool) -> ShareMode {
        static STEPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let next = share_mode_shown().next(forward, passive_enabled());
        let step = STEPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if let Ok(mut guard) = pending_share().lock() {
            *guard = Some((next, step));
        }
        thread::spawn(move || {
            thread::sleep(SHARE_SETTLE);
            let still = |g: &Option<(ShareMode, u64)>| g.is_some_and(|(_, s)| s == step);
            if !pending_share().lock().is_ok_and(|g| still(&g)) {
                return;
            }
            let st = ShareState::read();
            let up = st.active().unwrap_or(ShareMode::Off);
            // Passive may have come on while the row rested.
            let allowed = next != ShareMode::Hotspot || !passive_enabled();
            if up != next && allowed {
                if let Some(tool) = crate::xdg::cz_bin("cz-share") {
                    let _ = Command::new("sudo")
                        .arg("-n")
                        .arg(tool)
                        .arg(next.arg())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }
            if let Ok(mut guard) = pending_share().lock() {
                if still(&guard) {
                    *guard = None;
                }
            }
        });
        next
    }

    /// The hotspot password, from `cz-share psk` (the settings file is root's).
    pub fn share_psk() -> Option<String> {
        let tool = crate::xdg::cz_bin("cz-share")?;
        let out = Command::new("sudo").arg("-n").arg(tool).arg("psk").output().ok()?;
        let psk = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !psk.is_empty()).then_some(psk)
    }

    // ── 14-Pin Cap Header UART (`/dev/ttyS0` for LoRa/GNSS GPS) ───────────────

    /// As the firmware and `cz-boot-config` read it: the last line for this board counts.
    fn uart_enabled(config: &str) -> bool {
        let (mut ours, mut on) = (true, false);
        for line in config.lines().map(str::trim) {
            if let Some(section) = line.strip_prefix('[').and_then(|l| l.split(']').next()) {
                ours = matches!(section.trim().to_ascii_lowercase().as_str(), "all" | "cm0");
            } else if let Some(v) = line.strip_prefix("enable_uart=").filter(|_| ours) {
                on = v.trim() == "1";
            }
        }
        on
    }

    pub fn cap_uart_configured() -> bool {
        for p in ["/boot/firmware/config.txt", "/boot/config.txt"] {
            if let Ok(text) = std::fs::read_to_string(p) {
                return uart_enabled(&text);
            }
        }
        false
    }

    pub fn cap_uart_live() -> bool {
        Path::new("/dev/ttyS0").exists()
    }

    pub fn cap_uart_status() -> String {
        match (cap_uart_configured(), cap_uart_live()) {
            (true, true) => "< ON >".into(),
            (false, false) => "< OFF >".into(),
            (true, false) => "< ON (Reboot) >".into(),
            (false, true) => "< OFF (Reboot) >".into(),
        }
    }

    pub fn set_cap_uart(on: bool) -> bool {
        let Some(tool) = crate::xdg::cz_bin("cz-cap-uart") else {
            return false;
        };
        let arg = if on { "on" } else { "off" };
        Command::new("sudo").arg("-n").arg(tool).arg(arg).status().is_ok_and(|s| s.success())
    }

    pub fn toggle_cap_uart() -> Option<bool> {
        let next = !cap_uart_configured();
        set_cap_uart(next).then_some(next)
    }
}

pub use cz::*;

#[cfg(test)]
mod tests {
    /// The Grove mux reads low as UART: a modem on the Grove port answers only with
    /// `grove_fun` at 0. Reading it the other way round sends the user to the
    /// wrong setting.
    #[test]
    fn grove_mode_reads_low_as_uart() {
        use super::cz::Rail;
        assert_eq!(Rail::GroveMode.label(false), "< UART >");
        assert_eq!(Rail::GroveMode.label(true), "< I2C >");
        assert_eq!(Rail::Grove5v.label(true), "< ON >");
    }

    #[test]
    fn a_dim_panel_is_never_brighter_than_the_user_set_it() {
        use super::cz::shown_level;
        assert_eq!(shown_level(60, 100, false), 60);
        assert_eq!(shown_level(60, 100, true), 8);
        assert_eq!(shown_level(5, 100, true), 5);
        assert_eq!(shown_level(1, 7, true), 1);
    }

    #[test]
    fn a_saved_backlight_never_turns_the_panel_off() {
        use super::cz::backlight_choice;
        assert_eq!(backlight_choice(30, 100), Some(30));
        assert_eq!(backlight_choice(50, 255), Some(128));
        assert_eq!(backlight_choice(10, 4), Some(1));
        assert_eq!(backlight_choice(0, 100), None);
        assert_eq!(backlight_choice(101, 100), None);
    }

    #[test]
    fn brightness_and_dark_time_do_not_touch_each_other() {
        let json = cz::with_config_number("{\n  \"app_CLI\": 1\n}\n", "brightness", 30);
        let json = cz::with_config_number(&json, "dark_time", 300);
        let json = cz::with_config_number(&json, "brightness", 80);
        assert_eq!(json, "{\n  \"app_CLI\": 1,\n  \"brightness\": 80,\n  \"dark_time\": 300\n}\n");
        assert_eq!(cz::config_number(&json, "brightness"), Some(80));
        assert_eq!(cz::config_number(&json, "dark_time"), Some(300));
        assert_eq!(cz::config_number("{}", "brightness"), None);
    }

    /// The Net Sharing row reads `cz-share`'s state file: the mode that is up, the one
    /// on its way, and why sharing stopped. A step just asked for shows before any of
    /// them, since `cz-share` has yet to run.
    #[test]
    fn sharing_row_reads_cz_share_state() {
        use super::cz::*;
        let up = ShareState::parse(
            "MODE=hotspot\nIFACE=wlan0\nREASON=\nSSID=CZ-1a2b\nADDR=10.42.0.1/24\n",
        );
        assert_eq!(up.active(), Some(ShareMode::Hotspot));
        assert_eq!((up.ssid.as_str(), up.addr.as_str()), ("CZ-1a2b", "10.42.0.1/24"));
        assert_eq!(share_label(None, &up), "< Hotspot >");

        let refused = ShareState::parse("MODE=off\nIFACE=lan0\nREASON=dhcp-found\n");
        assert_eq!(refused.active(), None);
        assert_eq!(share_label(None, &refused), "< OFF (DHCP Found) >");
        assert!(refused.reason_long().unwrap().starts_with("lan0 is on a network"));

        let starting = ShareState::parse("MODE=starting-lan\nIFACE=lan0\n");
        assert_eq!((starting.active(), starting.starting()), (None, Some(ShareMode::Lan)));
        assert_eq!(share_label(None, &starting), "< To LAN... >");

        assert_eq!(share_label(Some(ShareMode::Hotspot), &refused), "< Hotspot... >");
        assert_eq!(share_label(Some(ShareMode::Off), &up), "< OFF >");
        assert_eq!(share_label(None, &ShareState::default()), "< OFF >");
        assert_eq!(ShareState::parse("MODE=off\nREASON=new-word\n").reason_short(), None);
        assert_eq!(ShareState::parse("MODE=bogus\n").active(), None);
    }

    #[test]
    fn a_posture_is_read_as_cz_stealth_saves_it() {
        use super::cz::Posture::{self, Off, Passive, Stealth};
        for (text, want) in [
            ("", Off),
            ("STEALTH_MODE=off\nPASSIVE_MODE=off\n", Off),
            ("STEALTH_MODE=on\nPASSIVE_MODE=off\n", Stealth),
            ("STEALTH_MODE=on\nPASSIVE_MODE=on\n", Passive),
            // Written by an older release, or by hand.
            ("STEALTH_MODE=\"on\"\n", Stealth),
            ("STEALTH_MODE=stealth\n", Stealth),
            ("STEALTH_MODE=passive\n", Passive),
            ("STEALTH_MODE=off\nPASSIVE_MODE=on\n", Off),
            ("STEALTH_MODE=on\nSTEALTH_MODE=off\n", Off),
            ("# STEALTH_MODE=on\n", Off),
        ] {
            assert_eq!(Posture::parse(text), want, "{text:?}");
        }
        assert_eq!(Posture::ALL.map(Posture::label), ["OFF", "Stealth", "Passive"]);
    }

    #[test]
    fn a_mounted_disk_is_not_shown_as_net() {
        use super::cz::{detect_gadget_dir, next_gadget};
        let dir = std::env::temp_dir().join(format!("cz-gadget-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mode = |functions: &[&str], ro: Option<&str>| {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for name in functions {
                std::fs::create_dir_all(dir.join(name).join("lun.0")).unwrap();
                if let Some(ro) = ro {
                    std::fs::write(dir.join(name).join("lun.0/ro"), ro).unwrap();
                }
            }
            detect_gadget_dir(&dir)
        };
        assert_eq!(mode(&[], None), "off");
        assert_eq!(mode(&["ncm.usb0"], None), "net");
        assert_eq!(mode(&["ncm.usb0", "hid.usb0"], None), "combo");
        for with in [&["ncm.usb0", "mass_storage.0"][..], &["hid.usb0", "mass_storage.0"]] {
            assert_eq!(mode(with, Some("1\n")), "iso", "{with:?}");
            assert_eq!(mode(with, Some("0\n")), "loot", "{with:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!((next_gadget("iso", true), next_gadget("loot", false)), ("off", "mtp"));
        assert_eq!((next_gadget("mtp", true), next_gadget("off", false)), ("off", "mtp"));
        assert_eq!(next_gadget("off", true), "net");
    }

    #[test]
    fn fast_steps_run_one_helper_at_a_time_and_end_with_the_last_value() {
        use super::cz::Latest;
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        use std::time::Duration;
        static ROW: Latest<u32> = Latest::new();
        static RUNS: AtomicU32 = AtomicU32::new(0);
        static NOW: AtomicU32 = AtomicU32::new(0);
        static SET: AtomicU32 = AtomicU32::new(0);
        fn helper(value: u32) {
            assert_eq!(NOW.fetch_add(1, SeqCst), 0, "two at once");
            std::thread::sleep(Duration::from_millis(60));
            SET.store(value, SeqCst);
            RUNS.fetch_add(1, SeqCst);
            NOW.fetch_sub(1, SeqCst);
        }
        let until = |done: &dyn Fn() -> bool| {
            for _ in 0..2000 {
                if done() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            panic!("too long");
        };
        for value in 1..=9 {
            ROW.ask(value, Duration::ZERO, helper);
            assert_eq!(ROW.pending(), Some(value));
        }
        until(&|| ROW.pending().is_none());
        assert_eq!(SET.load(SeqCst), 9);
        assert!(RUNS.load(SeqCst) <= 2, "{RUNS:?}");

        // One that comes while the helper runs gets the next run.
        ROW.ask(20, Duration::ZERO, helper);
        until(&|| NOW.load(SeqCst) == 1);
        ROW.ask(21, Duration::ZERO, helper);
        ROW.ask(22, Duration::ZERO, helper);
        until(&|| ROW.pending().is_none());
        assert_eq!(SET.load(SeqCst), 22);
        assert!(RUNS.load(SeqCst) <= 4, "{RUNS:?}");
    }

    #[test]
    fn passive_steps_past_the_hotspot() {
        use super::cz::ShareMode::{self, Hotspot, Lan, Off};
        for (i, mode) in ShareMode::ALL.into_iter().enumerate() {
            assert_eq!(mode as usize, i, "steps count on this order");
            assert_eq!(mode.next(true, false).next(false, false), mode);
        }
        assert_eq!((Off.next(true, false), Off.next(true, true)), (Hotspot, Lan));
        assert_eq!((Lan.next(false, false), Lan.next(false, true)), (Hotspot, Off));
        // One already up can still be left.
        assert_eq!((Hotspot.next(true, true), Hotspot.next(false, true)), (Lan, Off));
    }

    #[test]
    fn keyboard_layout_row_cycles_common_custom_and_more() {
        use super::cz::*;
        let l = |a: &str, v: &str| KbdItem::Layout((a.to_string(), v.to_string()));

        assert_eq!(kbd_label(&l("gb", "")), "UK");
        assert_eq!(kbd_label(&l("pl", "")), "pl");
        assert_eq!(kbd_label(&l("de", "nodeadkeys")), "de (nodeadkeys)");
        assert_eq!(kbd_label(&KbdItem::More), "More...");

        // No custom layout yet: the common ones, then More.
        let items = kbd_items(None);
        assert_eq!(items.len(), 9);
        assert_eq!(kbd_next(&items, &l("us", ""), true), l("gb", ""));
        assert_eq!(kbd_next(&items, &l("us", ""), false), KbdItem::More);
        assert_eq!(kbd_next(&items, &l("jp", ""), true), KbdItem::More);
        assert_eq!(kbd_next(&items, &KbdItem::More, true), l("us", ""));

        // One from the picker sits between them, and stays when another is chosen.
        let custom = parse_kbd_custom("de(nodeadkeys)\n");
        assert_eq!(custom, Some(("de".into(), "nodeadkeys".into())));
        let items = kbd_items(custom);
        assert_eq!(kbd_next(&items, &l("jp", ""), true), l("de", "nodeadkeys"));
        assert_eq!(kbd_next(&items, &l("de", "nodeadkeys"), true), KbdItem::More);
        assert_eq!(kbd_next(&items, &KbdItem::More, false), l("de", "nodeadkeys"));

        // A common layout is never the custom one; junk is not one at all.
        assert_eq!(parse_kbd_custom("gb"), None);
        assert_eq!(parse_kbd_custom("pl"), Some(("pl".into(), String::new())));
        assert_eq!(parse_kbd_custom("../x"), None);
        assert_eq!(parse_kbd_custom("de(bad"), None);
    }

    use super::*;

    #[test]
    fn dark_time_json_round_trips_preserving_other_keys() {
        let sample = "{\n  \"app_CLI\": 1,\n  \"dark_time\": 300,\n  \"volume\": 50\n}\n";
        assert_eq!(cz::config_number(sample, "dark_time"), Some(300));
        let updated = cz::with_config_number(sample, "dark_time", 60);
        assert_eq!(cz::config_number(&updated, "dark_time"), Some(60));
        assert!(updated.contains("\"app_CLI\": 1"));
        assert!(updated.contains("\"volume\": 50"));

        let fresh = cz::with_config_number("", "dark_time", 0);
        assert_eq!(cz::config_number(&fresh, "dark_time"), Some(0));
        assert_eq!(cz::format_timeout(0), "Never");
        assert_eq!(cz::format_timeout(300), "5m");
    }

    #[test]
    fn lcd_timeout_is_rounded_for_the_launcher_and_kept_exact_here() {
        let base = std::env::temp_dir().join(format!("cz-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cfg = base.join("cardputerzero/config.json");
        let in_launcher = |secs: u32| {
            std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
            std::fs::write(&cfg, format!("{{\n  \"dark_time\": {secs}\n}}\n")).unwrap();
        };
        let launcher = || {
            std::fs::read_to_string(&cfg)
                .ok()
                .and_then(|json| cz::config_number(&json, "dark_time"))
        };
        let settle = || {
            let (first, save) = cz::load_lcd_timeout_in(&base, &base.join("no-fallback"));
            if save {
                cz::save_lcd_timeout_in(&base, first).unwrap();
            }
            let again = cz::load_lcd_timeout_in(&base, &base.join("no-fallback"));
            assert_eq!(again, (first, false));
            (first.0, launcher())
        };

        // From an older version.
        for (old, rounded) in [(60, 60), (120, 60), (600, 300)] {
            let _ = std::fs::remove_dir_all(&base);
            in_launcher(old);
            assert_eq!(settle(), (old, Some(rounded)));
        }

        // A new device.
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(settle(), (120, None));

        for (ours, rounded) in
            [(0, 0), (10, 10), (30, 30), (60, 60), (120, 60), (300, 300), (600, 300)]
        {
            cz::save_lcd_timeout_in(&base, cz::with_dark_time(ours)).unwrap();
            assert_eq!(settle(), (ours, Some(rounded)));
        }

        // Set in the launcher, which does not have 120, 180 and 600 today.
        for (theirs, ours) in
            [(60, 60), (300, 300), (120, 120), (60, 60), (600, 600), (300, 300), (180, 120)]
        {
            in_launcher(theirs);
            assert_eq!(settle(), (ours, Some(theirs)));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn write_config_json_atomic_preserves_keys_and_leaves_no_temp_files() {
        let td = std::env::temp_dir().join(format!("cz-atomic-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        let cfg_dir = td.join("cardputerzero");
        let cfg = cfg_dir.join("config.json");

        cz::write_config_json_atomic(&cfg, "dark_time", 120).unwrap();
        let first = std::fs::read_to_string(&cfg).unwrap();
        assert_eq!(cz::config_number(&first, "dark_time"), Some(120));

        std::fs::write(
            &cfg,
            "{\n  \"app_CLI\": 1,\n  \"app_Game\": 0,\n  \"dark_time\": 120,\n  \"volume\": 65\n}\n",
        )
        .unwrap();
        cz::write_config_json_atomic(&cfg, "dark_time", 30).unwrap();
        cz::write_config_json_atomic(&cfg, "dark_time", 600).unwrap();

        let saved = std::fs::read_to_string(&cfg).unwrap();
        assert_eq!(cz::config_number(&saved, "dark_time"), Some(600));
        assert!(saved.contains("\"app_CLI\": 1"));
        assert!(saved.contains("\"app_Game\": 0"));
        assert!(saved.contains("\"volume\": 65"));

        let entries: Vec<String> = std::fs::read_dir(&cfg_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["config.json"]);

        let blocked = cfg_dir.join("dir-target");
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(cz::write_text_atomic(&blocked, "{}\n").is_err());
        let mut after_err: Vec<String> = std::fs::read_dir(&cfg_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        after_err.sort();
        assert_eq!(after_err, vec!["config.json", "dir-target"]);

        let _ = std::fs::remove_dir_all(&td);
    }

    #[test]
    fn m5ioe1_gpio_v2_ioctl_layouts_match_linux_uapi() {
        assert_eq!(cz::GPIO_GET_CHIPINFO_IOCTL, 0x8044_B401);
        assert_eq!(cz::GPIO_V2_GET_LINE_IOCTL, 0xC250_B407);
        assert_eq!(cz::GPIO_V2_LINE_SET_VALUES_IOCTL, 0xC010_B40F);
    }
}
