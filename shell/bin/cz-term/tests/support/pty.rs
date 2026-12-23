//! A command on a real PTY with a `Term` behind it, and no LCD.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use crate::term::Term;
use sys::Pty;

#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../../src/sys.rs"]
mod sys;

/// `src/sys.rs` needs Linux. Elsewhere, for local runs, this does the same reads and writes.
#[cfg(not(target_os = "linux"))]
mod sys {
    use std::fs::File;
    use std::io::{ErrorKind, Read, Write};
    use std::os::fd::OwnedFd;

    pub struct Pty {
        pub master: OwnedFd,
        pub pid: libc::pid_t,
    }

    impl Pty {
        pub fn read_all(&self, out: &mut Vec<u8>) -> Option<usize> {
            let mut f = File::from(self.master.try_clone().ok()?);
            let mut buf = [0u8; 4096];
            let mut got = 0;
            loop {
                match f.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        out.extend_from_slice(&buf[..n]);
                        got += n;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return Some(got),
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    _ => return if got > 0 { Some(got) } else { None },
                }
            }
        }

        pub fn write(&self, data: &[u8]) {
            if let Ok(fd) = self.master.try_clone() {
                let _ = File::from(fd).write_all(data);
            }
        }
    }

    pub fn set_nonblocking(fd: libc::c_int) {
        // SAFETY: fcntl on a descriptor this process owns.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL, 0);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

pub struct Session {
    pub term: Term,
    pty: Pty,
    child: Child,
}

fn check(rc: libc::c_int) -> io::Result<()> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Session {
    /// Starts `cmd` with the PTY as its terminal and its three standard streams.
    pub fn start(cols: usize, rows: usize, mut cmd: Command) -> io::Result<Session> {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: openpty writes the two descriptors, which nothing else owns.
        let (master, slave) = unsafe {
            let (name, modes, size) = (null_mut(), null_mut(), null_mut());
            check(libc::openpty(&mut master, &mut slave, name, modes, size))?;
            (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
        };
        let size =
            libc::winsize { ws_row: rows as u16, ws_col: cols as u16, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: TIOCSWINSZ reads the struct. The child must not hold the master, or the
        // PTY would never close.
        unsafe {
            check(libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ as _, &size))?;
            check(libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC))?;
        }
        cmd.stdin(slave.try_clone()?).stdout(slave.try_clone()?).stderr(slave);
        // As `child_env` and `child_unset` in main.rs.
        cmd.env("TERM", "xterm-256color").env("COLORTERM", "truecolor");
        cmd.env_remove("LINES").env_remove("COLUMNS");
        // SAFETY: setsid and ioctl are async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                check(libc::setsid())?;
                check(libc::ioctl(0, libc::TIOCSCTTY as _, 0))
            });
        }
        let child = cmd.spawn()?;
        sys::set_nonblocking(master.as_raw_fd());
        let pty = Pty { master, pid: child.id() as libc::pid_t };
        Ok(Session { term: Term::new(cols, rows), pty, child })
    }

    /// Reads, feeds the terminal and writes its replies, in the order of `App::drain_main` in
    /// main.rs, until the command is done. `None` when it is not done in time; then it is
    /// killed.
    pub fn run(&mut self, limit: Duration) -> io::Result<Option<ExitStatus>> {
        let end = Instant::now() + limit;
        let mut open = true;
        while Instant::now() < end {
            if open {
                open = self.pump(20);
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
            if let Some(status) = self.child.try_wait()? {
                // What it wrote last is still in the PTY.
                self.pump(0);
                return Ok(Some(status));
            }
        }
        // SAFETY: the child leads its own process group, from setsid above.
        unsafe { libc::kill(-self.pty.pid, libc::SIGKILL) };
        self.child.wait()?;
        Ok(None)
    }

    /// One turn of the loop; false when the PTY is closed.
    fn pump(&mut self, wait_ms: libc::c_int) -> bool {
        let mut fd =
            libc::pollfd { fd: self.pty.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut fd, 1, wait_ms) } <= 0 {
            return true;
        }
        let mut buf = Vec::new();
        let got = self.pty.read_all(&mut buf);
        self.term.feed(&buf);
        if !self.term.replies.is_empty() {
            self.pty.write(&self.term.replies);
            self.term.replies.clear();
        }
        got.is_some()
    }
}
