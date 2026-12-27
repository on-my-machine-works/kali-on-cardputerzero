//! Passphrases and PINs: they come from a pipe or the terminal, and leave no copy behind.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{compiler_fence, Ordering};

use cz_os::signals;

use super::error::{refused, Error, Result};

pub const MIN_PASSPHRASE: usize = 8;
pub const MAX_PASSPHRASE: usize = 255;
/// The longest line that a terminal gives.
const MAX_LINE: usize = 4096;

/// Overwrites `buf` in a way that the compiler cannot leave out.
pub fn scrub<T: Copy + Default>(buf: &mut [T]) {
    for x in buf {
        // SAFETY: `x` is a valid, aligned and exclusive reference.
        unsafe { std::ptr::write_volatile(x, T::default()) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Bytes that are zeroed when they go. The buffer never grows, because a `Vec` that
/// moves leaves its old bytes in the heap.
pub struct Secret(Vec<u8>);

impl Secret {
    fn with_capacity(size: usize) -> Self {
        Self(Vec::with_capacity(size))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    fn push(&mut self, byte: u8) -> bool {
        let room = self.0.len() < self.0.capacity();
        if room {
            self.0.push(byte);
        }
        room
    }

    /// All of the buffer, with the part that was never filled.
    fn scrub(&mut self) {
        self.0.resize(self.0.capacity(), 0);
        scrub(&mut self.0);
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.scrub();
    }
}

#[cfg(test)]
impl From<&[u8]> for Secret {
    fn from(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }
}

/// The characters of `bytes`. Each byte that is not UTF-8 counts as one of its own.
pub fn chars(bytes: &[u8]) -> Vec<u32> {
    let mut out = Vec::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.extend(chunk.valid().chars().map(u32::from));
        out.extend(chunk.invalid().iter().map(|b| 0xDC00 + u32::from(*b)));
    }
    out
}

/// The length as the user sees it: a broken character counts once.
fn length(bytes: &[u8]) -> usize {
    bytes
        .utf8_chunks()
        .map(|c| c.valid().chars().count() + usize::from(!c.invalid().is_empty()))
        .sum()
}

pub fn check_new(secret: &Secret) -> Result<()> {
    if length(secret.bytes()) < MIN_PASSPHRASE {
        return refused(format!("use {MIN_PASSPHRASE} or more characters"));
    }
    if secret.bytes().len() > MAX_PASSPHRASE {
        return refused("the passphrase is too long");
    }
    Ok(())
}

pub fn on_a_terminal() -> bool {
    // SAFETY: `isatty` only looks at the descriptor.
    unsafe { libc::isatty(0) == 1 }
}

/// One secret for each prompt: typed on a terminal, else a line of standard input each.
pub fn read_secrets<const N: usize>(prompts: [&str; N]) -> Result<[Secret; N]> {
    let typed = on_a_terminal();
    let mut secrets = Vec::with_capacity(N);
    for prompt in prompts {
        secrets.push(if typed { ask(prompt)? } else { piped(0)? });
    }
    Ok(secrets
        .try_into()
        .unwrap_or_else(|_| unreachable!("one secret for each prompt")))
}

fn piped(fd: RawFd) -> Result<Secret> {
    let mut line = Secret::with_capacity(MAX_PASSPHRASE);
    if !read_line(fd, &mut line)?.fits {
        return refused("the passphrase is too long");
    }
    Ok(line)
}

struct Line {
    fits: bool,
    ended: bool,
}

/// Byte by byte, so that nothing after the line ends up in a buffer that is not scrubbed.
fn read_line(fd: RawFd, line: &mut Secret) -> Result<Line> {
    let mut byte = [0u8];
    let mut end = Line {
        fits: true,
        ended: false,
    };
    loop {
        signals::wait_readable(fd)?;
        // SAFETY: `byte` is one writable byte.
        match unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) } {
            0 => break,
            1 if byte[0] == b'\n' => {
                end.ended = true;
                break;
            }
            1 if line.push(byte[0]) => {}
            1 => {
                end.fits = false;
                break;
            }
            _ => match std::io::Error::last_os_error() {
                e if e.kind() == std::io::ErrorKind::Interrupted => continue,
                e if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                e => return Err(e.into()),
            },
        }
    }
    scrub(&mut byte);
    Ok(end)
}

/// Puts the terminal back, also when a signal stops the prompt.
struct NoEcho {
    fd: RawFd,
    before: libc::termios,
}

impl NoEcho {
    fn on(fd: RawFd) -> Result<Self> {
        // SAFETY: `before` is plain data that `tcgetattr` fills in.
        let before = unsafe {
            let mut before: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut before) != 0 {
                return refused("cannot hide the passphrase on this terminal");
            }
            before
        };
        let mut quiet = before;
        quiet.c_lflag &= !libc::ECHO;
        // SAFETY: `quiet` is a complete termios.
        if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &quiet) } != 0 {
            return refused("cannot hide the passphrase on this terminal");
        }
        Ok(Self { fd, before })
    }
}

impl Drop for NoEcho {
    fn drop(&mut self) {
        // SAFETY: the settings that the terminal had.
        unsafe { libc::tcsetattr(self.fd, libc::TCSAFLUSH, &self.before) };
    }
}

fn ask(prompt: &str) -> Result<Secret> {
    // SAFETY: a constant path, and the new descriptor has no other owner.
    let tty = unsafe {
        let fd = libc::open(
            c"/dev/tty".as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        );
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
    };
    let (input, output) = tty
        .as_ref()
        .map_or((0, 2), |t| (t.as_raw_fd(), t.as_raw_fd()));
    let tell = |text: &str| {
        // SAFETY: `text` is valid for its length.
        unsafe { libc::write(output, text.as_ptr().cast(), text.len()) };
    };
    let mut line = Secret::with_capacity(MAX_LINE);
    let quiet = NoEcho::on(input)?;
    tell(&format!("{prompt}: "));
    let end = read_line(input, &mut line);
    drop(quiet);
    tell("\n");
    let end = end?;
    if !end.fits {
        return refused("the passphrase is too long");
    }
    if !end.ended && line.bytes().is_empty() {
        return Err(Error::Stopped);
    }
    Ok(line)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn pipe_with(data: &[u8]) -> OwnedFd {
        let mut fds = [0; 2];
        // SAFETY: two new descriptors, each with one owner here.
        let (r, w) = unsafe {
            assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC), 0);
            (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
        };
        std::fs::File::from(w).write_all(data).unwrap();
        r
    }

    #[test]
    fn scrubbing_leaves_no_byte_behind() {
        let mut words = [0xA5A5_A5A5u32; 33];
        scrub(&mut words);
        assert_eq!(words, [0; 33]);

        let mut secret = Secret::with_capacity(64);
        for b in b"correct horse" {
            assert!(secret.push(*b));
        }
        let (at, room) = (secret.0.as_ptr(), secret.0.capacity());
        secret.scrub();
        assert_eq!(secret.0.as_ptr(), at, "the buffer did not move");
        assert_eq!(secret.0, vec![0; room]);
    }

    #[test]
    fn a_secret_never_outgrows_its_buffer() {
        let mut secret = Secret::with_capacity(4);
        let at = secret.0.as_ptr();
        while secret.push(b'x') {}
        assert_eq!(secret.0.as_ptr(), at);
        assert_eq!(secret.0.len(), secret.0.capacity());
    }

    #[test]
    fn each_line_of_a_pipe_is_one_secret() {
        let pipe = pipe_with(b"old pass\nnew pass");
        assert_eq!(piped(pipe.as_raw_fd()).unwrap().bytes(), b"old pass");
        assert_eq!(piped(pipe.as_raw_fd()).unwrap().bytes(), b"new pass");
        assert_eq!(piped(pipe.as_raw_fd()).unwrap().bytes(), b"");
    }

    #[test]
    fn an_overlong_current_key_cannot_become_the_new_key() {
        let mut data = vec![b'x'; 300];
        data.extend_from_slice(b"\nnew password\n");
        let pipe = pipe_with(&data);
        let Err(e) = piped(pipe.as_raw_fd()) else {
            panic!("a key of 300 bytes was taken");
        };
        assert_eq!(e.to_string(), "the passphrase is too long");

        let mut longest = vec![b'x'; MAX_PASSPHRASE];
        longest.push(b'\n');
        let pipe = pipe_with(&longest);
        assert_eq!(
            piped(pipe.as_raw_fd()).unwrap().bytes().len(),
            MAX_PASSPHRASE
        );
    }

    #[test]
    fn a_new_passphrase_has_8_to_255_bytes() {
        assert!(check_new(&Secret::from(&b"12345678"[..])).is_ok());
        assert!(check_new(&Secret::from("pässwörd".as_bytes())).is_ok());
        for bad in [
            &b""[..],
            b"1234567",
            "sieben\u{fc}".as_bytes(),
            &[b'x'; 256],
        ] {
            assert!(check_new(&Secret::from(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn bytes_that_are_not_text_still_count() {
        assert_eq!(chars(b"a\xffb"), [97, 0xDCFF, 98]);
        assert_eq!(chars("ü".as_bytes()), [0xFC]);
        assert_eq!(length(b"a\xe2\x82b"), 3);
    }
}
