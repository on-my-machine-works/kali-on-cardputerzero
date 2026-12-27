//! Waits for a program and takes what it writes.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::process::Child;
use std::time::{Duration, Instant};

use super::{signals, Result};

/// The exit status, or minus the signal that ended the program. `None` when it still runs after
/// `limit`. `out` gets its standard output and its errors, when these are pipes.
pub fn wait(
    child: &mut Child,
    out: &mut [Vec<u8>; 2],
    limit: Option<Duration>,
) -> Result<Option<i32>> {
    let mut pipes = [
        child.stdout.take().map(OwnedFd::from),
        child.stderr.take().map(OwnedFd::from),
    ];
    let until = limit.map(|t| Instant::now() + t);
    // SAFETY: plain values, and the new descriptor has no other owner.
    let exit = unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, child.id(), 0) as RawFd;
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
    };
    loop {
        let ended = child.try_wait()?;
        read_ready(&mut pipes, out)?;
        if let Some(status) = ended {
            let signal = || -status.signal().unwrap_or(1);
            return Ok(Some(status.code().unwrap_or_else(signal)));
        }
        let now = Instant::now();
        if until.is_some_and(|t| now >= t) {
            return Ok(None);
        }
        let fds = pipes.iter().chain([&exit]).flatten();
        let fds: Vec<_> = fds.map(|p| p.as_raw_fd()).collect();
        let look_again = exit.is_none().then(|| now + Duration::from_millis(5));
        signals::poll(&fds, [until, look_again].into_iter().flatten().min())?;
    }
}

/// Takes what is there now. A pipe can stay open in a program that the child left running.
fn read_ready(pipes: &mut [Option<OwnedFd>; 2], out: &mut [Vec<u8>; 2]) -> Result<()> {
    let mut buf = [0u8; 4096];
    for (slot, out) in pipes.iter_mut().zip(out) {
        while let Some(pipe) = slot {
            let mut ready = libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid entry, and no wait.
            if unsafe { libc::poll(&mut ready, 1, 0) } != 1 {
                break;
            }
            // SAFETY: the buffer is valid for its length, and the descriptor is open.
            let n = unsafe { libc::read(ready.fd, buf.as_mut_ptr().cast(), buf.len()) };
            match usize::try_from(n) {
                Ok(0) => *slot = None,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => {
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::Interrupted {
                        return Err(e.into());
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    fn sh(script: &str, limit: Option<Duration>) -> (Option<i32>, [Vec<u8>; 2]) {
        let mut child = Command::new("/bin/sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = [Vec::new(), Vec::new()];
        let code = wait(&mut child, &mut out, limit).unwrap();
        if code.is_none() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        (code, out)
    }

    #[test]
    fn long_output_on_both_pipes_does_not_block() {
        let script = "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2; exit 3";
        let (code, out) = sh(script, None);
        assert_eq!((code, out.map(|o| o.len())), (Some(3), [300_000; 2]));
    }

    #[test]
    fn a_program_ends_with_its_status_or_a_signal_or_too_late() {
        assert_eq!(sh("echo a; echo b >&2", None).1, [b"a\n", b"b\n"]);
        assert_eq!(sh("kill -9 $$", None).0, Some(-9));
        let limit = Some(Duration::from_millis(100));
        assert_eq!(
            sh("echo a; exec sleep 20", limit),
            (None, [b"a\n".into(), vec![]])
        );
    }

    #[test]
    fn a_program_that_is_left_in_the_background_does_not_block() {
        let start = Instant::now();
        assert_eq!(sh("sleep 3 & echo ready", None).1[0], b"ready\n");
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
