//! CardputerZero ST7789v3 PWM backlight, M5IOE1 expansion rails, Web KVM, and Stealth controls.
//!
//! CardputerZero exposes its ST7789v3 PWM backlight at `/sys/class/backlight/backlight`
//! and its M5IOE1 I2C GPIO/power muxes under `/sys/class/leds/`:
//!   - `ext_5v_out`       : External 5V power rail (`0` = OFF, `1` = ON)
//!   - `grove_5v_out`     : HY2.0-4P Grove 5V rail (`0` = OFF, `1` = ON)
//!   - `grove_fun`        : Grove pin mux (`0` = UART on GPIO14/15, `1` = I2C1 on GPIO2/3,
//!     as M5Stack documents it and as a UART modem on the port confirms)
//!   - `ext_usb_gpio_fun` : USB-C OTG mux (`0` = Host, `1` = Device/OTG)

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::thread;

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

        pub fn status(self) -> String {
            let Ok(text) = std::fs::read_to_string(self.path()) else {
                return "N/A".into();
            };
            self.label(text.trim().parse::<u32>().unwrap_or(0) != 0).into()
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
                        "< OTG >"
                    } else {
                        "< Host >"
                    }
                }
            }
        }

        pub fn toggle(self) -> bool {
            let p = Path::new(self.path());
            let Ok(text) = std::fs::read_to_string(p) else {
                return false;
            };
            let cur = text.trim().parse::<u32>().unwrap_or(0);
            let next = if cur == 0 { "1" } else { "0" };
            std::fs::write(p, next).is_ok()
        }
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

    pub fn backlight_percent() -> Option<u8> {
        let dir = backlight_dir()?;
        let cur: u32 = std::fs::read_to_string(dir.join("brightness")).ok()?.trim().parse().ok()?;
        let max: u32 = std::fs::read_to_string(dir.join("max_brightness"))
            .ok()?
            .trim()
            .parse()
            .ok()
            .filter(|&m| m > 0)?;
        let effective = if cur == 0 {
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

    fn load_saved_backlight() -> Option<u32> {
        if let Some(v) = saved_backlight_raw().lock().ok().and_then(|g| *g) {
            return Some(v);
        }
        std::fs::read_to_string(saved_bl_path())
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&v| v > 0)
    }

    fn write_backlight_raw(dir: &Path, raw_val: u32) {
        if raw_val > 0 {
            let bl_power = dir.join("bl_power");
            if std::fs::read_to_string(&bl_power).ok().is_some_and(|s| s.trim() != "0") {
                let _ = std::fs::write(&bl_power, "0");
            }
        }
        let _ = std::fs::write(dir.join("brightness"), raw_val.to_string());
    }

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
        write_backlight_raw(&dir, raw_val);
        true
    }

    /// Whether the ST7789v3 PWM backlight is currently turned off (`brightness == 0`
    /// or `bl_power != 0`). Returns `false` when no sysfs backlight node exists.
    pub fn backlight_is_off() -> bool {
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
        let Ok(cur_txt) = std::fs::read_to_string(dir.join("brightness")) else { return false };
        let cur = cur_txt.trim().parse::<u32>().unwrap_or(0);
        if cur > 0 {
            persist_saved_backlight(cur);
            write_backlight_raw(&dir, 0);
        }
        true
    }

    /// Restore the ST7789v3 PWM backlight after sleep, screen lock, or service restart.
    pub fn wake_backlight() -> bool {
        let Some(dir) = backlight_dir() else { return false };
        let Ok(cur_txt) = std::fs::read_to_string(dir.join("brightness")) else { return false };
        let cur = cur_txt.trim().parse::<u32>().unwrap_or(0);
        let bl_off =
            std::fs::read_to_string(dir.join("bl_power")).ok().is_some_and(|s| s.trim() != "0");
        if cur > 0 && !bl_off {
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
    const FALLBACK_TIMEOUT_FILE: &str = "/var/lib/flipctl/lcd-timeout";

    fn cz_config_json_path() -> PathBuf {
        crate::xdg::config_dir().join("cardputerzero/config.json")
    }

    pub fn parse_dark_time_json(json: &str) -> Option<u32> {
        let key_pos = json.find("\"dark_time\"")?;
        let after_key = &json[key_pos + "\"dark_time\"".len()..];
        let colon = after_key.find(':')?;
        let val_part = after_key[colon + 1..].trim_start();
        let digits: String = val_part.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u32>().ok()
    }

    pub fn update_dark_time_json(json: &str, secs: u32) -> String {
        if let Some(key_pos) = json.find("\"dark_time\"") {
            let after_key = &json[key_pos + "\"dark_time\"".len()..];
            if let Some(colon_rel) = after_key.find(':') {
                let val_start = key_pos + "\"dark_time\"".len() + colon_rel + 1;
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
                    out.push_str(&secs.to_string());
                    out.push_str(&json[num_start + num_len..]);
                    return out;
                }
            }
        }
        let trimmed = json.trim_end();
        if let Some(without_brace) = trimmed.strip_suffix('}') {
            let body = without_brace.trim_end();
            let sep = if body.ends_with('{') { "\n" } else { ",\n" };
            format!("{body}{sep}  \"dark_time\": {secs}\n}}\n")
        } else {
            format!("{{\n  \"dark_time\": {secs}\n}}\n")
        }
    }

    fn normalize_timeout(raw: u32) -> u32 {
        if raw == 0 {
            return 0;
        }
        TIMEOUT_STEPS.iter().copied().skip(1).min_by_key(|&s| s.abs_diff(raw)).unwrap_or(120)
    }

    pub(super) fn read_lcd_timeout_from_paths(cfg_json: &Path, fallback: &Path) -> u32 {
        std::fs::read_to_string(cfg_json)
            .ok()
            .and_then(|s| parse_dark_time_json(&s))
            .or_else(|| {
                std::fs::read_to_string(fallback).ok().and_then(|s| s.trim().parse::<u32>().ok())
            })
            .map(normalize_timeout)
            .unwrap_or(120)
    }

    fn read_lcd_timeout_from_disk() -> u32 {
        read_lcd_timeout_from_paths(&cz_config_json_path(), Path::new(FALLBACK_TIMEOUT_FILE))
    }

    fn timeout_cache() -> &'static Mutex<u32> {
        static TIMEOUT: OnceLock<Mutex<u32>> = OnceLock::new();
        TIMEOUT.get_or_init(|| Mutex::new(read_lcd_timeout_from_disk()))
    }

    pub(super) fn reload_lcd_timeout_from(cfg_json: &Path, fallback: &Path) {
        let fresh = read_lcd_timeout_from_paths(cfg_json, fallback);
        if let Ok(mut g) = timeout_cache().lock() {
            *g = fresh;
        }
    }

    pub fn reload_lcd_timeout() {
        reload_lcd_timeout_from(&cz_config_json_path(), Path::new(FALLBACK_TIMEOUT_FILE));
    }

    pub fn lcd_timeout_secs() -> u32 {
        timeout_cache().lock().map(|g| *g).unwrap_or(120)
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

    fn persist_lcd_timeout(secs: u32) {
        if let Ok(mut g) = timeout_cache().lock() {
            *g = secs;
        }
        thread::spawn(move || {
            let cfg_path = cz_config_json_path();
            if let Some(parent) = cfg_path.parent() {
                if parent.exists() || crate::xdg::user_home().is_dir() {
                    let _ = std::fs::create_dir_all(parent);
                    let existing = std::fs::read_to_string(&cfg_path).unwrap_or_default();
                    let updated = update_dark_time_json(&existing, secs);
                    if std::fs::write(&cfg_path, &updated).is_ok() {
                        return;
                    }
                }
            }
            if let Some(parent) = Path::new(FALLBACK_TIMEOUT_FILE).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(FALLBACK_TIMEOUT_FILE, format!("{secs}\n"));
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
        persist_lcd_timeout(next);
        true
    }

    pub fn cycle_lcd_timeout() -> bool {
        let cur = lcd_timeout_secs();
        let idx = TIMEOUT_STEPS.iter().position(|&s| s == cur).unwrap_or(0);
        let next = TIMEOUT_STEPS[(idx + 1) % TIMEOUT_STEPS.len()];
        persist_lcd_timeout(next);
        true
    }

    const GADGET_MODES: [&str; 5] = ["off", "net", "hid", "combo", "mtp"];

    fn pending_gadget() -> &'static Mutex<Option<(&'static str, std::time::Instant)>> {
        static PENDING: OnceLock<Mutex<Option<(&'static str, std::time::Instant)>>> =
            OnceLock::new();
        PENDING.get_or_init(|| Mutex::new(None))
    }

    pub fn usb_gadget_mode() -> &'static str {
        if let Ok(mut guard) = pending_gadget().lock() {
            if let Some((mode, until)) = *guard {
                if std::time::Instant::now() < until {
                    return mode;
                }
                *guard = None;
            }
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

    fn detect_gadget_dir(cfg: &Path) -> &'static str {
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
                }
            }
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
        matches!(usb_gadget_mode(), "net" | "combo" | "mtp")
    }

    fn gadget_tool() -> Option<PathBuf> {
        crate::xdg::cz_bin("cz-flipper-gadget").or_else(|| crate::xdg::cz_bin("cz-usb-gadget"))
    }

    /// Enable USB Ethernet gadget (`net`, or `combo` if HID was active) so `10.55.0.1` comes up.
    pub fn enable_usb_gadget_net() -> bool {
        let cur = usb_gadget_mode();
        let mode: &'static str = if cur == "hid" { "combo" } else { "net" };
        let Some(tool) = gadget_tool() else {
            return false;
        };
        if let Ok(mut guard) = pending_gadget().lock() {
            *guard =
                Some((mode, std::time::Instant::now() + std::time::Duration::from_millis(3000)));
        }
        thread::spawn(move || {
            let _ = Command::new("sudo").arg("-n").arg(tool).arg(mode).status();
        });
        true
    }

    pub fn step_usb_gadget(forward: bool) -> bool {
        let cur = usb_gadget_mode();
        let idx = GADGET_MODES.iter().position(|&m| m == cur).unwrap_or(0);
        let next = if forward {
            (idx + 1) % GADGET_MODES.len()
        } else {
            (idx + GADGET_MODES.len() - 1) % GADGET_MODES.len()
        };
        let mode = GADGET_MODES[next];
        let Some(tool) = gadget_tool() else {
            return false;
        };
        if let Ok(mut guard) = pending_gadget().lock() {
            *guard =
                Some((mode, std::time::Instant::now() + std::time::Duration::from_millis(2500)));
        }
        thread::spawn(move || {
            let _ = Command::new("sudo").arg("-n").arg(tool).arg(mode).status();
        });
        true
    }

    const HDMI_MODES: [&str; 3] = ["auto", "always", "off"];

    fn pending_hdmi() -> &'static Mutex<Option<(&'static str, std::time::Instant)>> {
        static PENDING: OnceLock<Mutex<Option<(&'static str, std::time::Instant)>>> =
            OnceLock::new();
        PENDING.get_or_init(|| Mutex::new(None))
    }

    pub fn hdmi_mode() -> &'static str {
        if let Ok(mut guard) = pending_hdmi().lock() {
            if let Some((mode, until)) = *guard {
                if std::time::Instant::now() < until {
                    return mode;
                }
                *guard = None;
            }
        }
        if let Ok(text) = std::fs::read_to_string("/etc/default/cz-hdmi-desktop") {
            for line in text.lines() {
                if let Some(val) = line.trim().strip_prefix("HDMI_DESKTOP_MODE=") {
                    return match val.trim_matches('"') {
                        "always" => "always",
                        "off" => "off",
                        _ => "auto",
                    };
                }
            }
        }
        "auto"
    }

    pub fn hdmi_status() -> String {
        format!("< {} >", hdmi_mode())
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
        let mode = HDMI_MODES[next];
        if let Ok(mut guard) = pending_hdmi().lock() {
            *guard =
                Some((mode, std::time::Instant::now() + std::time::Duration::from_millis(2500)));
        }
        thread::spawn(move || {
            let _ = Command::new("sudo").arg("-n").arg(tool).arg(mode).status();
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

    fn pending_kbd() -> &'static Mutex<Option<(KbdLayout, std::time::Instant)>> {
        static PENDING: OnceLock<Mutex<Option<(KbdLayout, std::time::Instant)>>> = OnceLock::new();
        PENDING.get_or_init(|| Mutex::new(None))
    }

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
        if let Ok(mut guard) = pending_kbd().lock() {
            if let Some((layout, until)) = guard.clone() {
                if std::time::Instant::now() < until {
                    return layout;
                }
                *guard = None;
            }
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
        if let Ok(mut guard) = pending_kbd().lock() {
            *guard = Some((
                layout.clone(),
                std::time::Instant::now() + std::time::Duration::from_millis(2500),
            ));
        }
        thread::spawn(move || {
            let mut cmd = Command::new("sudo");
            cmd.arg("-n").arg(tool).arg("set").arg(&layout.0);
            if !layout.1.is_empty() {
                cmd.arg(&layout.1);
            }
            let _ = cmd.status();
        });
        true
    }

    // ── Hostile-Network Stealth Mode (`cz-stealth`) & `:8899` Web KVM Policy ──

    fn pending_stealth() -> &'static Mutex<Option<(bool, std::time::Instant)>> {
        static PENDING: OnceLock<Mutex<Option<(bool, std::time::Instant)>>> = OnceLock::new();
        PENDING.get_or_init(|| Mutex::new(None))
    }

    pub fn stealth_enabled() -> bool {
        if let Ok(mut guard) = pending_stealth().lock() {
            if let Some((on, until)) = *guard {
                if std::time::Instant::now() < until {
                    return on;
                }
                *guard = None;
            }
        }
        if let Ok(text) = std::fs::read_to_string("/etc/default/cz-stealth") {
            for line in text.lines() {
                if let Some(val) = line.trim().strip_prefix("STEALTH_MODE=") {
                    return val.trim_matches('"') == "on";
                }
            }
        }
        false
    }

    pub fn stealth_status() -> String {
        if stealth_enabled() {
            "< ON >".into()
        } else {
            "< OFF >".into()
        }
    }

    pub fn toggle_stealth() -> bool {
        let Some(tool) = crate::xdg::cz_bin("cz-stealth") else {
            return false;
        };
        let next = !stealth_enabled();
        if let Ok(mut guard) = pending_stealth().lock() {
            *guard =
                Some((next, std::time::Instant::now() + std::time::Duration::from_millis(2500)));
        }
        let arg = if next { "on" } else { "off" };
        thread::spawn(move || {
            let _ = Command::new("sudo").arg("-n").arg(tool).arg(arg).status();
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
        if next != WebKvmMode::Off {
            let _ = web_kvm_pin();
        }
        next
    }

    pub fn web_kvm_pin() -> String {
        use std::io::Read;
        if let Some(existing) = crate::xdg::read_pref("remote_pin") {
            let trimmed = existing.trim();
            if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_digit()) {
                return trimmed.to_string();
            }
        }
        let mut bytes = [0u8; 4];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = f.read_exact(&mut bytes);
        }
        let num = 100_000 + (u32::from_le_bytes(bytes) % 900_000);
        let pin = format!("{num:06}");
        let _ = crate::xdg::write_pref("remote_pin", &format!("{pin}\n"));
        pin
    }

    pub fn web_kvm_status() -> String {
        match web_kvm_mode() {
            WebKvmMode::Off => "< Off >".into(),
            WebKvmMode::Usb => format!("< USB: {} >", web_kvm_pin()),
            WebKvmMode::Lan => {
                if stealth_enabled() {
                    "< Off (Stealth) >".into()
                } else {
                    format!("< LAN: {} >", web_kvm_pin())
                }
            }
        }
    }

    // ── 14-Pin Cap Header UART (`/dev/ttyS0` for LoRa/GNSS GPS) ───────────────

    pub fn cap_uart_configured() -> bool {
        for p in ["/boot/firmware/config.txt", "/boot/config.txt"] {
            if let Ok(text) = std::fs::read_to_string(p) {
                return text.lines().any(|l| l.trim() == "enable_uart=1");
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
        assert_eq!(cz::parse_dark_time_json(sample), Some(300));
        let updated = cz::update_dark_time_json(sample, 60);
        assert_eq!(cz::parse_dark_time_json(&updated), Some(60));
        assert!(updated.contains("\"app_CLI\": 1"));
        assert!(updated.contains("\"volume\": 50"));

        let fresh = cz::update_dark_time_json("", 0);
        assert_eq!(cz::parse_dark_time_json(&fresh), Some(0));
        assert_eq!(cz::format_timeout(0), "Never");
        assert_eq!(cz::format_timeout(300), "5m");
    }

    #[test]
    fn reload_lcd_timeout_picks_up_external_config_json_edits() {
        let td = std::env::temp_dir().join(format!("cz-timeout-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();
        let cfg = td.join("config.json");
        let fb = td.join("lcd-timeout");

        std::fs::write(&cfg, "{\n  \"dark_time\": 60\n}\n").unwrap();
        cz::reload_lcd_timeout_from(&cfg, &fb);
        assert_eq!(cz::lcd_timeout_secs(), 60);

        // Simulate external edit (e.g. M5 APPLaunch updating dark_time after OnceLock init)
        std::fs::write(&cfg, "{\n  \"dark_time\": 300\n}\n").unwrap();
        cz::reload_lcd_timeout_from(&cfg, &fb);
        assert_eq!(cz::lcd_timeout_secs(), 300);

        let _ = std::fs::remove_dir_all(&td);
    }
}
