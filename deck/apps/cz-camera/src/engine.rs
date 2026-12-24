//! `cz-camera-engine` from this side: the process, its events and its frames.

use std::ffi::CString;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const VIEW_W: u32 = 188;
pub const VIEW_H: u32 = 141;

const HEADER: usize = 16;
const PIXELS: usize = (VIEW_W * VIEW_H * 3) as usize;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Ready {
        full: bool,
    },
    Busy,
    NoCamera,
    Failed,
    Frame(u32),
    Saved {
        id: u32,
    },
    Lost {
        id: u32,
        why: String,
    },
    Code {
        id: u32,
        symbology: String,
        text: String,
    },
    NoCode {
        id: u32,
    },
    Image {
        id: u32,
        w: i32,
        h: i32,
    },
    Bad {
        id: u32,
    },
    Shown {
        x: i32,
        y: i32,
    },
    Gone,
}

fn unhex(text: &str) -> Option<String> {
    let bytes: Option<Vec<u8>> = (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect();
    Some(String::from_utf8_lossy(&bytes?).into_owned())
}

pub fn parse(line: &str) -> Option<Event> {
    let mut words = line.split(' ');
    let verb = words.next()?;
    let mut num = || words.next()?.parse::<i32>().ok();
    Some(match verb {
        "f" => Event::Frame(num()? as u32),
        "ready" => Event::Ready {
            full: line.ends_with(" full"),
        },
        "busy" => Event::Busy,
        "nocamera" => Event::NoCamera,
        "failed" => Event::Failed,
        "saved" => Event::Saved { id: num()? as u32 },
        "nocode" => Event::NoCode { id: num()? as u32 },
        "bad" => Event::Bad { id: num()? as u32 },
        "image" => Event::Image {
            id: num()? as u32,
            w: num()?,
            h: num()?,
        },
        "shown" => Event::Shown {
            x: num()?,
            y: num()?,
        },
        "lost" => {
            let id = num()? as u32;
            Event::Lost {
                id,
                why: words.collect::<Vec<_>>().join(" "),
            }
        }
        "code" => {
            let id = num()? as u32;
            Event::Code {
                id,
                symbology: words.next()?.into(),
                text: unhex(words.next()?)?,
            }
        }
        _ => return None,
    })
}

pub struct Frames {
    at: *const u8,
    _fd: OwnedFd,
}

impl Frames {
    fn new() -> io::Result<Self> {
        let name = CString::new("cz-camera-frame")?;
        // SAFETY: plain calls on a file of our own; the mapping is checked.
        unsafe {
            let fd: RawFd = libc::memfd_create(name.as_ptr(), 0); // inherited on purpose
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = OwnedFd::from_raw_fd(fd);
            let len = HEADER + PIXELS;
            if libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) != 0 {
                return Err(io::Error::last_os_error());
            }
            let at = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            );
            if at == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                at: at.cast(),
                _fd: fd,
            })
        }
    }

    /// Copy the newest whole picture. False when there is none, or one is being drawn.
    pub fn copy(&self, out: &mut [u8]) -> bool {
        // SAFETY: the mapping holds the header and PIXELS bytes for as long as `self`.
        unsafe {
            let seq = &*self.at.add(4).cast::<AtomicU32>();
            let before = seq.load(Ordering::Acquire);
            if before == 0 || before % 2 == 1 || out.len() != PIXELS {
                return false;
            }
            std::ptr::copy_nonoverlapping(self.at.add(HEADER), out.as_mut_ptr(), PIXELS);
            fence(Ordering::Acquire);
            seq.load(Ordering::Relaxed) == before
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        // SAFETY: mapped in `new` with this length.
        unsafe { libc::munmap(self.at.cast_mut().cast(), HEADER + PIXELS) };
    }
}

pub struct Engine {
    child: Child,
    commands: ChildStdin,
    pub frames: Frames,
}

impl Engine {
    /// `on_event` runs on a reader thread.
    pub fn start(on_event: impl Fn(Event) + Send + 'static) -> io::Result<Self> {
        let frames = Frames::new()?;
        let exe = std::env::var_os("CZ_CAMERA_ENGINE")
            .unwrap_or_else(|| "/usr/bin/cz-camera-engine".into());
        let mut child = Command::new(exe)
            .args([
                frames._fd.as_raw_fd().to_string(),
                VIEW_W.to_string(),
                VIEW_H.to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let commands = child.stdin.take().expect("piped");
        let events = BufReader::new(child.stdout.take().expect("piped"));
        std::thread::Builder::new()
            .name("cz-engine".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                for line in events.lines().map_while(Result::ok) {
                    if let Some(event) = parse(&line) {
                        on_event(event);
                    }
                }
                on_event(Event::Gone);
            })?;
        Ok(Self {
            child,
            commands,
            frames,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn send(&mut self, command: &str) {
        let _ = writeln!(self.commands, "{command}");
    }
}

/// The camera stops in far less. A camera driver that hangs keeps the engine until a reboot, and
/// the screen must not wait for that.
const STOP_WAIT: Duration = Duration::from_secs(1);

impl Drop for Engine {
    fn drop(&mut self) {
        // It removes the file it is writing and stops the camera.
        // SAFETY: the child is not reaped yet, so the pid is still its own.
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        let until = Instant::now() + STOP_WAIT;
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() >= until {
                eprintln!("cz-camera: the engine does not end");
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_read_from_their_lines() {
        assert_eq!(parse("f 910"), Some(Event::Frame(910)));
        assert_eq!(
            parse("ready 3280 2464 full"),
            Some(Event::Ready { full: true })
        );
        assert_eq!(
            parse("ready 1640 1232 binned"),
            Some(Event::Ready { full: false })
        );
        assert_eq!(
            parse("saved 3 3280 2464 900 3"),
            Some(Event::Saved { id: 3 })
        );
        assert_eq!(
            parse("lost 4 No space left on device"),
            Some(Event::Lost {
                id: 4,
                why: "No space left on device".into()
            })
        );
        assert_eq!(
            parse("code 5 QR-Code 610ac3a9"),
            Some(Event::Code {
                id: 5,
                symbology: "QR-Code".into(),
                text: "a\né".into()
            })
        );
        for bad in [
            "",
            "f",
            "f x",
            "code 5 QR-Code 6",
            "code 5 QR-Code zz",
            "image 1 2",
            "hello",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
