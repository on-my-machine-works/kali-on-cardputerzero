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
    use std::io::{ErrorKind, Read};
    use std::os::fd::{AsRawFd, OwnedFd};

    use crate::tx::{TxQueue, READ_MAX};

    pub struct Pty {
        pub master: OwnedFd,
        pub pid: libc::pid_t,
        tx: TxQueue,
    }

    impl Pty {
        pub fn new(master: OwnedFd, pid: libc::pid_t) -> Pty {
            // SAFETY: fcntl on a descriptor this process owns.
            unsafe {
                let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL, 0);
                libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
            Pty { master, pid, tx: TxQueue::default() }
        }

        pub fn read_all(&mut self, out: &mut Vec<u8>) -> Option<usize> {
            let mut f = File::from(self.master.try_clone().ok()?);
            let mut buf = [0u8; 4096];
            let mut got = 0;
            while got < READ_MAX {
                match f.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        out.extend_from_slice(&buf[..n]);
                        got += n;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return Some(got),
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    _ if got > 0 => break,
                    _ => {
                        self.tx.clear();
                        return None;
                    }
                }
            }
            Some(got)
        }

        #[cfg(test)]
        pub fn write(&mut self, data: &[u8]) {
            self.tx.push(data);
            self.flush();
        }

        pub fn reply(&mut self, replies: &mut Vec<u8>) {
            self.flush();
            self.tx.push_replies(replies);
            replies.clear();
            self.flush();
        }

        pub fn flush(&mut self) {
            if let Ok(fd) = self.master.try_clone() {
                self.tx.flush(&mut File::from(fd));
            }
        }

        pub fn poll_fd(&self) -> libc::pollfd {
            libc::pollfd { fd: self.master.as_raw_fd(), events: self.tx.events(), revents: 0 }
        }

        #[cfg(test)]
        pub fn queued(&self) -> usize {
            self.tx.len()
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
        let pty = Pty::new(master, child.id() as libc::pid_t);
        Ok(Session { term: Term::new(cols, rows), pty, child })
    }

    /// Runs the loop until the command is done. `None` when it is not done in time; then it
    /// is killed.
    pub fn run(&mut self, limit: Duration) -> io::Result<Option<ExitStatus>> {
        let end = Instant::now() + limit;
        let mut open = true;
        while Instant::now() < end {
            if open {
                open = self.pump(20).is_some();
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
            if let Some(status) = self.child.try_wait()? {
                // What it wrote last is still in the PTY.
                while Instant::now() < end && self.pump(0).is_some_and(|n| n > 0) {}
                return Ok(Some(status));
            }
        }
        // SAFETY: the child leads its own process group, from setsid above.
        unsafe { libc::kill(-self.pty.pid, libc::SIGKILL) };
        self.child.wait()?;
        Ok(None)
    }

    /// Runs the loop until the terminal is as `done` wants it; false when the time is up.
    #[cfg(test)]
    pub fn run_until(&mut self, limit: Duration, done: impl Fn(&Term) -> bool) -> bool {
        let end = Instant::now() + limit;
        while !done(&self.term) {
            if Instant::now() >= end || self.pump(20).is_none() {
                return false;
            }
        }
        true
    }

    /// What the user pastes, as in main.rs.
    #[cfg(test)]
    pub fn paste(&mut self, text: &str) {
        self.pty.write(&crate::tx::paste_bytes(text, self.term.bracketed_paste));
    }

    /// What the user types.
    #[cfg(test)]
    pub fn write(&mut self, data: &[u8]) {
        self.pty.write(data);
    }

    /// How many bytes the command has not taken yet.
    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.pty.queued()
    }

    /// One turn of the main loop in main.rs, with the same order: write what waits, read, feed
    /// the terminal, reply. How much it read, or `None` when the PTY is closed.
    fn pump(&mut self, wait_ms: libc::c_int) -> Option<usize> {
        let mut fd = self.pty.poll_fd();
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut fd, 1, wait_ms) } <= 0 {
            return Some(0);
        }
        self.pty.flush();
        if fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
            return Some(0);
        }
        let mut buf = Vec::new();
        let got = self.pty.read_all(&mut buf);
        self.term.feed(&buf);
        self.pty.reply(&mut self.term.replies);
        got
    }
}
