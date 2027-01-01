//! The M5IOE1 power chip (`0x4f` on `i2c-1`), from what its kernel drivers report.
//!
//! This app sends nothing to the chip: the address belongs to the `m5ioe1` driver.

use std::fs;
use std::io::ErrorKind;

use cz_cap::sysfs::sysfs_root;
use cz_cap::{BusFault, RailStatus};
use cz_kit::{Kv, Tone};

pub const ADDR: u8 = 0x4f;

/// From `powerfail_suo`, version 4 and later.
const STATUS: &str = "sys/devices/platform/powerfail/m5ioe1_status";
const DEVICE: &str = "sys/bus/i2c/devices/1-004f";
const HW_ID: &str = "proc/cardputerzero_hw_id";

/// A switch-off needs this long to save everything.
const SAFE_HOLD_MS: u16 = 6000;

/// One read of the chip. A line that is missing or damaged leaves `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub uid: Option<u16>,
    pub rev: Option<u8>,
    pub ready: Option<bool>,
    pub gpio_lock: Option<bool>,
    pub off_delay_ms: Option<u16>,
    pub det_th_mv: Option<u16>,
    pub state: Option<u8>,
    pub hw_version: Option<u8>,
    pub led_status: Option<u8>,
    pub minor: Option<u8>,
    pub det_mv: Option<u16>,
    /// Shift, Fn and Sym
    pub key_leds: [Option<u8>; 3],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The registers, through the driver of the power switch
    Live,
    /// That driver is older and has no such file
    Basic,
    /// The file is there, but the read failed
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub source: Source,
    /// The `m5ioe1` driver has the chip.
    pub bound: bool,
    pub snapshot: Snapshot,
}

fn number(text: &str) -> Option<u16> {
    match text.strip_prefix("0x") {
        Some(hex) => u16::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

fn byte(text: &str) -> Option<u8> {
    number(text)?.try_into().ok()
}

fn flag(text: &str) -> Option<bool> {
    match number(text)? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

impl Snapshot {
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            let value = value.trim();
            match key.trim() {
                "uid" => s.uid = number(value),
                "rev" => s.rev = byte(value),
                "ready" => s.ready = flag(value),
                "gpio_lock" => s.gpio_lock = flag(value),
                "pwr_off_delay_ms" => s.off_delay_ms = number(value),
                "pwr_det_th_mv" => s.det_th_mv = number(value),
                "pwr_state" => s.state = byte(value),
                "hw_version" => s.hw_version = byte(value),
                "pwr_led_status" => s.led_status = byte(value),
                "minor_version" => s.minor = byte(value),
                "pwr_det_mv" => s.det_mv = number(value),
                "key_led1" => s.key_leds[0] = byte(value),
                "key_led2" => s.key_leds[1] = byte(value),
                "key_led3" => s.key_leds[2] = byte(value),
                _ => {}
            }
        }
        s
    }
}

/// Takes seconds when `i2c-1` is blocked.
pub fn read() -> Status {
    let root = sysfs_root();
    let bound = root.join(DEVICE).join("driver").exists();
    let (source, snapshot) = match fs::read_to_string(root.join(STATUS)) {
        Ok(text) => (Source::Live, Snapshot::parse(&text)),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let id = fs::read_to_string(root.join(HW_ID)).unwrap_or_default();
            let snapshot = Snapshot {
                hw_version: byte(&id.trim().to_ascii_lowercase()),
                ..Snapshot::default()
            };
            (Source::Basic, snapshot)
        }
        Err(_) => (Source::Failed, Snapshot::default()),
    };
    Status {
        source,
        bound,
        snapshot,
    }
}

/// The names that `cz-board` uses.
pub fn board_name(hw_version: u8) -> String {
    match hw_version {
        3 => "V0.3 (pre-release)".into(),
        6 => "V0.6 (retail)".into(),
        7..=10 => format!("V{hw_version} (retail)"),
        _ => format!("unknown (0x{hw_version:02x})"),
    }
}

fn state_name(state: u8) -> String {
    match state {
        0 => "IDLE".into(),
        1 => "POWER_ON".into(),
        2 => "DBOUNCE (switch moved)".into(),
        3 => "POWER_OFF (countdown)".into(),
        4 => "OFF_TO_IDLE".into(),
        _ => format!("unknown ({state})"),
    }
}

fn led_mode(mode: Option<u8>) -> &'static str {
    match mode {
        Some(0) => "GPIO",
        Some(1) => "slow",
        Some(2) => "fast",
        Some(3) => "on",
        _ => "?",
    }
}

fn volts(mv: u32) -> String {
    format!("{}.{:02} V", mv / 1000, mv % 1000 / 10)
}

/// `None` is a value that could not be read.
fn line(key: &str, value: Option<(String, Tone)>) -> Kv {
    let (text, tone) = value.unwrap_or(("--".into(), Tone::Dim));
    Kv::new(key, text).tone(tone)
}

fn plain(text: String) -> (String, Tone) {
    (text, Tone::Fg)
}

fn power_led(bits: u8) -> String {
    let parts = [
        (0x01, "detect"),
        (0x02, "hold"),
        (0x04, "key LEDs"),
        (0x10, "backlight"),
    ];
    let on: Vec<_> = parts
        .iter()
        .filter(|(bit, _)| bits & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let on = if on.is_empty() {
        "nothing on".into()
    } else {
        on.join(", ")
    };
    format!("0x{bits:02x} ({on})")
}

pub fn heading(status: Option<&Status>, fault: Option<BusFault>) -> (String, Tone) {
    let (text, tone) = match status {
        _ if fault.is_some() => ("i2c-1 is blocked: no live values", Tone::Warn),
        None => ("Reading the power chip...", Tone::Dim),
        Some(s) => match s.source {
            Source::Live => ("M5IOE1 at 0x4f, live from the kernel", Tone::Ok),
            Source::Basic => ("M5IOE1 at 0x4f, older driver: no registers", Tone::Warn),
            Source::Failed => ("M5IOE1 at 0x4f does not answer", Tone::Bad),
        },
    };
    (text.into(), tone)
}

pub fn items(status: Option<&Status>, rails: Option<&RailStatus>) -> Vec<Kv> {
    let none = Snapshot::default();
    let s = status.map_or(&none, |s| &s.snapshot);
    let board = s.hw_version.map(|v| match s.minor {
        Some(minor) => plain(format!("{}, minor {minor}", board_name(v))),
        None => plain(board_name(v)),
    });
    let chip = match (s.uid, s.rev) {
        (None, None) => None,
        (uid, rev) => Some(plain(format!(
            "UID {}, REV {}",
            uid.map_or("--".into(), |v| format!("0x{v:04x}")),
            rev.map_or("--".into(), |v| format!("0x{v:02x}")),
        ))),
    };
    let driver = status.map(|s| {
        if s.bound {
            ("m5ioe1".into(), Tone::Ok)
        } else {
            ("not loaded".into(), Tone::Bad)
        }
    });
    let ready = s.ready.map(|on| {
        if on {
            ("yes".into(), Tone::Ok)
        } else {
            ("no, key LEDs show the start pattern".into(), Tone::Warn)
        }
    });
    let lock = s.gpio_lock.map(|on| {
        if on {
            ("on, protects the power pin".into(), Tone::Ok)
        } else {
            ("off".into(), Tone::Warn)
        }
    });
    let state = s
        .state
        .map(|v| (state_name(v), if v == 1 { Tone::Ok } else { Tone::Warn }));
    let hold = s.off_delay_ms.map(|ms| {
        let tone = if ms >= SAFE_HOLD_MS {
            Tone::Ok
        } else {
            Tone::Warn
        };
        (format!("{ms} ms after switch-off"), tone)
    });
    // A divider on the board halves the voltage.
    let sense = s.det_mv.map(|mv| {
        plain(format!(
            "{mv} mV (~{} battery/input)",
            volts(u32::from(mv) * 2)
        ))
    });
    let keys = s.key_leds.iter().any(Option::is_some).then(|| {
        let [shift, func, sym] = s.key_leds.map(led_mode);
        plain(format!("Shift {shift}, Fn {func}, Sym {sym}"))
    });
    let header_5v = rails.and_then(|r| r.ext_5v_out).map(|on| {
        if on {
            ("ON".into(), Tone::Ok)
        } else {
            ("OFF".into(), Tone::Dim)
        }
    });
    let mux = rails.and_then(|r| r.ext_usb_gpio_fun).map(|hub| {
        plain(if hub {
            "USB hub port 4".into()
        } else {
            "GPIO23/26 on the header".into()
        })
    });
    vec![
        line("Board", board),
        line("State", state),
        line("Hold", hold),
        line("Sense", sense),
        line("Ready", ready),
        line("Pin lock", lock),
        line("14P 5V", header_5v),
        line("14P USB", mux),
        line("Keys", keys),
        line("Flags", s.led_status.map(|v| plain(power_led(v)))),
        line(
            "Detect",
            s.det_th_mv
                .map(|mv| plain(format!("switch is ON above {mv} mV"))),
        ),
        line("Chip", chip),
        line("Driver", driver),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const FULL: &str = include_str!("../tests/fixtures/probe/m5ioe1_status.txt");

    fn live(text: &str) -> Status {
        Status {
            source: Source::Live,
            bound: true,
            snapshot: Snapshot::parse(text),
        }
    }

    fn text(items: &[Kv]) -> String {
        items
            .iter()
            .map(|kv| format!("{}: {}\n", kv.key, kv.value))
            .collect()
    }

    #[test]
    fn a_full_snapshot_gives_every_value() {
        let rails = RailStatus {
            ext_5v_out: Some(true),
            ext_usb_gpio_fun: Some(false),
            ..RailStatus::default()
        };
        assert_eq!(
            text(&items(Some(&live(FULL)), Some(&rails))),
            "Board: V0.6 (retail), minor 1\n\
             State: POWER_ON\n\
             Hold: 8000 ms after switch-off\n\
             Sense: 2071 mV (~4.14 V battery/input)\n\
             Ready: yes\n\
             Pin lock: on, protects the power pin\n\
             14P 5V: ON\n\
             14P USB: GPIO23/26 on the header\n\
             Keys: Shift GPIO, Fn fast, Sym on\n\
             Flags: 0x13 (detect, hold, backlight)\n\
             Detect: switch is ON above 1000 mV\n\
             Chip: UID 0x1234, REV 0x5a\n\
             Driver: m5ioe1\n"
        );
    }

    #[test]
    fn every_board_version_has_its_name() {
        for (version, name) in [
            (0x03, "V0.3 (pre-release)"),
            (0x06, "V0.6 (retail)"),
            (0x07, "V7 (retail)"),
            (0x08, "V8 (retail)"),
            (0x09, "V9 (retail)"),
            (0x0a, "V10 (retail)"),
            (0x00, "unknown (0x00)"),
            (0x0b, "unknown (0x0b)"),
        ] {
            assert_eq!(board_name(version), name);
            let s = Snapshot::parse(&format!("hw_version=0x{version:02x}\n"));
            assert_eq!(s.hw_version, Some(version));
        }
    }

    #[test]
    fn damaged_lines_lose_only_their_own_value() {
        let s = Snapshot::parse(
            "uid=0x12345\nrev\nready=2\n=5\ngpio_lock = 1 \npwr_off_delay_ms=-1\n\
             pwr_state=300\nhw_version=0xzz\npwr_det_mv=\nnew_field=7\nkey_led2=1\nkey_le",
        );
        let want = Snapshot {
            gpio_lock: Some(true),
            key_leds: [None, Some(1), None],
            ..Snapshot::default()
        };
        assert_eq!(s, want);
        assert_eq!(Snapshot::parse(""), Snapshot::default());
        let shown = text(&items(Some(&live("key_led2=1\nrev=0x41\n")), None));
        assert!(shown.contains("Keys: Shift ?, Fn slow, Sym ?\n"), "{shown}");
        assert!(shown.contains("Chip: UID --, REV 0x41\n"), "{shown}");
        assert!(
            shown.contains("Board: --\nState: --\nHold: --\n"),
            "{shown}"
        );
    }

    #[test]
    fn what_is_wrong_has_another_colour() {
        let bad = live("ready=0\ngpio_lock=0\npwr_state=3\npwr_off_delay_ms=2000\n");
        let items = items(Some(&bad), None);
        for key in ["Ready", "Pin lock", "State", "Hold"] {
            let kv = items.iter().find(|kv| kv.key == key).unwrap();
            assert_eq!(kv.tone, Tone::Warn, "{key}");
        }
    }

    #[test]
    fn all_text_fits_on_the_panel() {
        let mut widest = live(FULL);
        widest.snapshot.led_status = Some(0xff);
        widest.snapshot.key_leds = [Some(0); 3];
        widest.snapshot.off_delay_ms = Some(u16::MAX);
        widest.snapshot.minor = Some(u8::MAX);
        widest.snapshot.hw_version = Some(3);
        widest.snapshot.ready = Some(false);
        widest.snapshot.state = Some(2);
        let rails = RailStatus {
            ext_usb_gpio_fun: Some(false),
            ..RailStatus::default()
        };
        for kv in items(Some(&widest), Some(&rails)) {
            assert_eq!(cz_kit::geometry::fit_px(&kv.key, 52), kv.key);
            assert_eq!(cz_kit::geometry::fit_px(&kv.value, 232), kv.value);
        }
    }
}
