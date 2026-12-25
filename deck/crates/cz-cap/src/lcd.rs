//! Brings the LCD back when it stops with a change of the header's 5 V.
//!
//! A command that arrives broken while a Cap gets its power can stop the LCD (see `power`). The
//! backlight stays on, the picture is gone and nothing reports it: the LCD has no read line. It
//! sends a pulse for each frame on `GPIO5` (TE), 62 per second. The command for that is at the end
//! of the driver's init file (`build.sh`), and the driver sends that file when it starts the LCD
//! and at each reset.
//!
//! Neither the check nor the reset needs root: `GPIO5` and the `reset` file belong to `gpio`.
//! Flipper Zero Unleashed looks for the pulse itself and runs `cz-cap check-lcd` without one.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::gnss::real_hardware;
use crate::io::{monotonic_ns, GpioLine, LineMode};
use crate::pins::{GPIO_LCD_TE, LCD_DRM, LCD_INIT, LCD_SPI_RESET};
use crate::sysfs::{lock_path, read_rails, sysfs_root};

/// Three frames.
const PULSE_WAIT: Duration = Duration::from_millis(50);

/// The MIPI command that starts the pulses.
const TEAR_ON: u8 = 0x35;
/// `"MIPI DBI"`, seven zeros and the version. The commands follow.
const INIT_HEADER: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LcdState {
    Running,
    /// It had stopped, and works again after a reset.
    Recovered,
    /// The resets did not help.
    Silent,
    /// No pulse, but none is expected now. Or another program looks at the pin.
    Unknown,
}

trait Lcd {
    fn pulse(&mut self) -> bool;
    fn pulse_expected(&self) -> bool;
    fn reset(&mut self) -> io::Result<()>;
    /// Whether the header has power. A Cap that does not work can keep a reset from the LCD then.
    fn header_on(&self) -> bool;
    fn give_up(&mut self);
}

fn recover(lcd: &mut impl Lcd) -> LcdState {
    if lcd.pulse() {
        return LcdState::Running;
    }
    if !lcd.pulse_expected() {
        return LcdState::Unknown;
    }
    for _ in 0..2 {
        if lcd.reset().is_ok() && lcd.pulse() {
            return LcdState::Recovered;
        }
    }
    if !lcd.header_on() {
        lcd.give_up();
    }
    LcdState::Silent
}

struct Panel {
    te: GpioLine,
}

impl Panel {
    /// Keeps the pin until the end, so that two programs do not reset the LCD at the same time.
    fn open() -> Option<Self> {
        for _ in 0..5 {
            match GpioLine::request(GPIO_LCD_TE, LineMode::InputRising, "cz-cap-lcd") {
                Ok(te) => return Some(Self { te }),
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Lcd for Panel {
    fn pulse(&mut self) -> bool {
        self.te.wait_for_edge(PULSE_WAIT)
    }

    fn pulse_expected(&self) -> bool {
        !silent_marker().exists() && init_starts_pulses() && display_on() && !shutting_down()
    }

    fn reset(&mut self) -> io::Result<()> {
        reset_lcd_panel()
    }

    fn header_on(&self) -> bool {
        read_rails().ext_5v_out == Some(true)
    }

    fn give_up(&mut self) {
        let _ = fs::write(silent_marker(), "");
    }
}

/// For the moment after the 5 V of the header went on or off. With a working LCD it returns at the
/// next pulse, 16 ms at most. A reset takes 0.3 s.
pub fn check_lcd() -> LcdState {
    if !real_hardware() {
        return LcdState::Unknown;
    }
    let state = Panel::open().map_or(LcdState::Unknown, |mut panel| recover(&mut panel));
    match state {
        LcdState::Recovered => eprintln!("cz-cap: the LCD had stopped, and a reset fixed it"),
        LcdState::Silent => eprintln!("cz-cap: the LCD has stopped, and a reset does not help"),
        LcdState::Running => {
            let _ = fs::remove_file(silent_marker());
        }
        LcdState::Unknown => {}
    }
    state
}

pub fn reset_lcd_panel() -> io::Result<()> {
    fs::write(sysfs_root().join(LCD_SPI_RESET), "1")?;
    repaint();
    Ok(())
}

/// The memory of the LCD holds an old or broken picture after a reset, and `czctl` sends only
/// what changes.
fn repaint() {
    if let Ok(mut czctl) = UnixStream::connect(lock_path().with_file_name("flipctl.sock")) {
        let _ = czctl.write_all(b"repaint\n");
    }
}

/// The resets did not bring the pulses back, so there are no other ones before the next boot.
fn silent_marker() -> PathBuf {
    lock_path().with_file_name("cz-lcd-silent")
}

/// Whether the driver has an init file that starts the pulses. It reads the file at boot, so a
/// newer file does not count yet.
fn init_starts_pulses() -> bool {
    let path = sysfs_root().join(LCD_INIT);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let boot = now.saturating_sub(monotonic_ns() / 1_000_000_000);
    let old = fs::metadata(&path).is_ok_and(|m| m.ctime() < boot as i64);
    old && fs::read(&path).is_ok_and(|init| has_command(&init, TEAR_ON))
}

/// The commands are `command, number of parameters, parameters`.
fn has_command(init: &[u8], wanted: u8) -> bool {
    let mut rest = init.get(INIT_HEADER..).unwrap_or_default();
    while let [command, parameters, tail @ ..] = rest {
        if *command == wanted {
            return true;
        }
        rest = tail.get(usize::from(*parameters)..).unwrap_or_default();
    }
    false
}

/// Whether the kernel has the display on. It sends the init file when it turns the display on
/// again. A dark backlight is not "off": the LCD runs on.
fn display_on() -> bool {
    let entries = |path: &Path| fs::read_dir(path).into_iter().flatten().flatten();
    let says = |path: &Path, name: &str, value: &str| {
        fs::read_to_string(path.join(name)).is_ok_and(|s| s.trim() == value)
    };
    entries(&sysfs_root().join(LCD_DRM))
        .flat_map(|card| entries(&card.path()).collect::<Vec<_>>())
        .any(|c| says(&c.path(), "enabled", "enabled") && says(&c.path(), "dpms", "On"))
}

fn shutting_down() -> bool {
    Command::new("systemctl")
        .arg("is-system-running")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.stdout.trim_ascii() == b"stopping")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ENV_LOCK;

    #[derive(Default)]
    struct Fake {
        dead: bool,
        reset_helps: bool,
        header_on: bool,
        not_expected: bool,
        resets: usize,
        gave_up: bool,
    }

    impl Lcd for Fake {
        fn pulse(&mut self) -> bool {
            !self.dead
        }

        fn pulse_expected(&self) -> bool {
            !self.not_expected
        }

        fn reset(&mut self) -> io::Result<()> {
            self.resets += 1;
            self.dead = !self.reset_helps;
            Ok(())
        }

        fn header_on(&self) -> bool {
            self.header_on
        }

        fn give_up(&mut self) {
            self.gave_up = true;
        }
    }

    #[test]
    fn only_a_silent_lcd_is_reset() {
        let mut running = Fake::default();
        assert_eq!(recover(&mut running), LcdState::Running);
        assert_eq!(running.resets, 0);

        let mut dead = Fake {
            dead: true,
            reset_helps: true,
            ..Fake::default()
        };
        assert_eq!(recover(&mut dead), LcdState::Recovered);
        assert_eq!((dead.resets, dead.gave_up), (1, false));

        let mut broken = Fake {
            dead: true,
            ..Fake::default()
        };
        assert_eq!(recover(&mut broken), LcdState::Silent);
        assert_eq!((broken.resets, broken.gave_up), (2, true));

        // The Cap is in the way: the check after its 5 V went off tries again.
        let mut disturbed = Fake {
            dead: true,
            header_on: true,
            ..Fake::default()
        };
        assert_eq!(recover(&mut disturbed), LcdState::Silent);
        assert!(!disturbed.gave_up);
        disturbed.header_on = false;
        disturbed.reset_helps = true;
        assert_eq!(recover(&mut disturbed), LcdState::Recovered);

        let mut off = Fake {
            dead: true,
            not_expected: true,
            ..Fake::default()
        };
        assert_eq!(recover(&mut off), LcdState::Unknown);
        assert_eq!((off.resets, off.gave_up), (0, false));
    }

    /// The start and the end of the file, with the value `35` as a parameter too.
    const INIT: &[u8] = b"MIPI DBI\0\0\0\0\0\0\0\x01\x11\x00\x00\x01\x78\xb7\x01\x35\x29\x00";

    #[test]
    fn the_init_file_tells_whether_there_are_pulses() {
        assert!(!has_command(INIT, TEAR_ON));
        assert!(has_command(&[INIT, b"\x35\x01\x00"].concat(), TEAR_ON));
        assert!(!has_command(&INIT[..INIT.len() - 3], TEAR_ON));
        assert!(!has_command(b"", TEAR_ON));
    }

    /// After an update and before the restart, the driver still has the old init file.
    #[test]
    fn a_new_init_file_counts_after_the_next_start() {
        let _g = ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("cz-cap-init-{}", std::process::id()));
        let path = root.join(LCD_INIT);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, [INIT, b"\x35\x01\x00"].concat()).unwrap();
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &root);
        assert!(has_command(&fs::read(&path).unwrap(), TEAR_ON));
        assert!(!init_starts_pulses());
        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_kernel_tells_whether_the_display_is_on() {
        let _g = ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("cz-cap-lcd-{}", std::process::id()));
        let connector = root.join(LCD_DRM).join("card0/card0-SPI-1");
        fs::create_dir_all(&connector).unwrap();
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &root);
        let on = |enabled: &str, dpms: &str| {
            fs::write(connector.join("enabled"), enabled).unwrap();
            fs::write(connector.join("dpms"), dpms).unwrap();
            display_on()
        };
        assert!(on("enabled\n", "On\n"));
        assert!(!on("disabled\n", "On\n"));
        assert!(!on("enabled\n", "Off\n"));
        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        let _ = fs::remove_dir_all(&root);
    }
}
