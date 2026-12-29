//! The speaker of the device. `Speaker` in czctl turns it on or off for every program, and the
//! apps that play a sound follow it.
//!
//! The driver mutes the speaker while headphones are in the jack. When they come out, it turns
//! the speaker on, also when the setting is off.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

const PREF: &str = "speaker";
pub const CARD: &str = "ES8389Audio";
const JACK_INPUT: &str = "ES8389-Audio Headphones";
const SW_HEADPHONE_INSERT: u16 = 2;
const EV_SW: u16 = 5;
const EVIOCGSW_8: libc::c_ulong = 0x8008_451b;

fn dir() -> PathBuf {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("XDG_CONFIG_HOME")
        .unwrap_or_else(|| var("HOME").unwrap_or_else(|| "/home/kali".into()).join(".config"))
        .join("czctl")
}

/// The setting. It is on until somebody turns it off.
pub fn on() -> bool {
    on_in(&dir())
}

fn on_in(dir: &Path) -> bool {
    fs::read_to_string(dir.join(PREF)).map_or(true, |saved| saved.trim() != "off")
}

/// Saves the setting. [`rest`] makes the speaker follow it.
pub fn save(on: bool) -> io::Result<()> {
    save_in(&dir(), on)
}

fn save_in(dir: &Path, on: bool) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{PREF}.tmp.{}", std::process::id()));
    fs::write(&tmp, if on { "on\n" } else { "off\n" })
        .and_then(|()| fs::rename(&tmp, dir.join(PREF)))
        .inspect_err(|_| drop(fs::remove_file(&tmp)))
}

fn amixer(args: &[&str]) -> Option<bool> {
    let out = Command::new("/usr/bin/amixer")
        .args(["-c", CARD])
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    parse_switch(&String::from_utf8_lossy(&out.stdout)).filter(|_| out.status.success())
}

fn parse_switch(text: &str) -> Option<bool> {
    match text.lines().find_map(|l| l.trim().strip_prefix(": values="))? {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Whether the amplifier can sound now.
pub fn switch() -> Option<bool> {
    amixer(&["cget", "name=Speaker Switch"])
}

/// True only when the switch reads back as set.
pub fn set_switch(on: bool) -> bool {
    amixer(&["cset", "name=Speaker Switch", if on { "on" } else { "off" }]) == Some(on)
}

pub fn rest() -> bool {
    set_switch(false)
}

fn jack_stream_active(jack: &File) -> bool {
    // SAFETY: `Es8389Jack` holds an exclusive `flock` on the jack input device while playing.
    let rc = unsafe { libc::flock(jack.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        unsafe {
            libc::flock(jack.as_raw_fd(), libc::LOCK_UN);
        }
        false
    } else {
        true
    }
}

/// The sensor in the jack. A V0.3 board has none.
pub fn open_jack() -> io::Result<File> {
    for dir in fs::read_dir("/sys/class/input")?.flatten() {
        let name = fs::read_to_string(dir.path().join("device/name")).unwrap_or_default();
        if name.trim() == JACK_INPUT && dir.file_name().as_encoded_bytes().starts_with(b"event") {
            return File::open(Path::new("/dev/input").join(dir.file_name()));
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

pub fn read_jack(jack: &File) -> Option<bool> {
    let mut bits = [0u8; 8];
    // SAFETY: `EVIOCGSW_8` writes at most 8 bytes into `bits`.
    let got = unsafe { libc::ioctl(jack.as_raw_fd(), EVIOCGSW_8 as _, bits.as_mut_ptr()) };
    (got >= 0).then_some(bits[0] & 1 << SW_HEADPHONE_INSERT != 0)
}

/// Whether headphones are in the jack, or `None` without a sensor.
pub fn plugged() -> Option<bool> {
    read_jack(&open_jack().ok()?)
}

/// Waits until headphones come out.
fn wait_for_unplug(jack: &mut impl Read) -> io::Result<()> {
    const TIME: usize = std::mem::size_of::<libc::timeval>();
    let mut event = [0u8; std::mem::size_of::<libc::input_event>()];
    loop {
        jack.read_exact(&mut event)?;
        let half = |at: usize| u16::from_ne_bytes([event[TIME + at], event[TIME + at + 1]]);
        // type, code, value
        if (half(0), half(2)) == (EV_SW, SW_HEADPHONE_INSERT) && event[TIME + 4..] == [0; 4] {
            return Ok(());
        }
    }
}

/// Keeps the speaker amplifier off at idle from boot and after headphones are unplugged (when
/// the kernel jack driver turns `Speaker Switch` on by itself).
pub fn follow() {
    // The switch gets the state of the last shutdown first.
    let restored = Path::new("/run/systemd/units/invocation:alsa-restore.service");
    let card = Path::new("/proc/asound").join(CARD);
    loop {
        for _ in 0..60 {
            if card.exists() && fs::symlink_metadata(restored).is_ok() {
                break;
            }
            thread::sleep(Duration::from_secs(1));
        }
        let Ok(mut jack) = open_jack() else {
            rest();
            return;
        };
        if !jack_stream_active(&jack) {
            rest();
        }
        while wait_for_unplug(&mut jack).is_ok() {
            rest();
        }
        thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speaker_is_on_until_somebody_turns_it_off() {
        let dir = std::env::temp_dir().join(format!("cz-speaker-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(on_in(&dir), "no file");
        for on in [false, true, false] {
            save_in(&dir, on).unwrap();
            assert_eq!(on_in(&dir), on);
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file stays");
        fs::write(dir.join(PREF), "loud").unwrap();
        assert!(on_in(&dir), "only off is off");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_mixer_answer_is_read_strictly() {
        let on = "numid=21,iface=MIXER,name='Speaker Switch'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values=on\n";
        assert_eq!(parse_switch(on), Some(true));
        assert_eq!(parse_switch(&on.replace("=on", "=off")), Some(false));
        assert_eq!(parse_switch(&on.replace("=on", "=on,off")), None);
        assert_eq!(parse_switch(""), None);
    }

    #[test]
    fn only_headphones_that_come_out_end_the_wait() {
        let event = |kind: u16, code: u16, value: i32| {
            let mut e = vec![0u8; std::mem::size_of::<libc::timeval>()];
            e.extend(kind.to_ne_bytes());
            e.extend(code.to_ne_bytes());
            e.extend(value.to_ne_bytes());
            e
        };
        // A microphone, headphones that go in, and the end of a report.
        let others = [event(EV_SW, 4, 0), event(EV_SW, 2, 1), event(0, 0, 0)].concat();
        assert!(wait_for_unplug(&mut &others[..]).is_err());
        let all = [others, event(EV_SW, 2, 0), event(0, 0, 0)].concat();
        let mut left = &all[..];
        wait_for_unplug(&mut left).unwrap();
        assert_eq!(left.len(), event(0, 0, 0).len(), "it stops there");
    }
}
