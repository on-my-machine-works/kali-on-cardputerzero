//! SIGTERM, SIGHUP and SIGINT end a command at its next step, so that it can undo its changes.

use std::cell::Cell;
use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use super::{Error, Result};

static CAUGHT: AtomicBool = AtomicBool::new(false);
static WAKE_READ: AtomicI32 = AtomicI32::new(-1);
static WAKE_WRITE: AtomicI32 = AtomicI32::new(-1);

thread_local! {
    static HELD: Cell<bool> = const { Cell::new(false) };
}

extern "C" fn caught(_: libc::c_int) {
    // SAFETY: only async-signal-safe calls, and `errno` is put back.
    unsafe {
        let errno = *libc::__errno_location();
        CAUGHT.store(true, Ordering::Release);
        libc::write(WAKE_WRITE.load(Ordering::Acquire), [1u8].as_ptr().cast(), 1);
        *libc::__errno_location() = errno;
    }
}

/// The pipe and the handlers stay until the program ends.
pub fn install() -> Result<()> {
    if WAKE_READ.load(Ordering::Acquire) >= 0 {
        return Ok(());
    }
    let mut fds = [0; 2];
    // SAFETY: `fds` takes two descriptors. The handler is async-signal-safe.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) != 0 {
            return Err(io::Error::last_os_error().into());
        }
        WAKE_READ.store(fds[0], Ordering::Release);
        WAKE_WRITE.store(fds[1], Ordering::Release);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = caught as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
    Ok(())
}

/// `Stopped` once for each time that a signal came.
pub fn check() -> Result<()> {
    if HELD.get() || !CAUGHT.load(Ordering::Acquire) {
        return Ok(());
    }
    forget();
    Err(Error::Stopped)
}

/// Drops a signal that came during `uninterrupted`.
pub fn forget() {
    let mut buf = [0u8; 16];
    // SAFETY: a non-blocking pipe, or -1 before `install`.
    while unsafe {
        libc::read(
            WAKE_READ.load(Ordering::Acquire),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    } > 0
    {}
    CAUGHT.store(false, Ordering::Release);
}

/// A signal waits until `work` is done.
pub fn uninterrupted<T>(work: impl FnOnce() -> T) -> T {
    let before = HELD.replace(true);
    let out = work();
    HELD.set(before);
    out
}

/// Waits until one of `fds` can be read or `until` is there. Closed descriptors count as ready.
pub fn poll(fds: &[RawFd], until: Option<Instant>) -> Result<Vec<bool>> {
    let entry = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut set: Vec<_> = fds.iter().map(|fd| entry(*fd)).collect();
    if !HELD.get() {
        // Before `install` this is -1, which `poll` skips.
        set.push(entry(WAKE_READ.load(Ordering::Acquire)));
    }
    check()?;
    let wait = until.map_or(-1, |t| {
        let left = t.saturating_duration_since(Instant::now());
        // Rounded up, or the last millisecond becomes a busy loop.
        i32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
    });
    // SAFETY: `set` is valid for its length.
    let n = unsafe { libc::poll(set.as_mut_ptr(), set.len() as libc::nfds_t, wait) };
    if n < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e.into());
        }
        set.iter_mut().for_each(|p| p.revents = 0);
    }
    check()?;
    Ok(set[..fds.len()].iter().map(|p| p.revents != 0).collect())
}

pub fn wait_readable(fd: RawFd) -> Result<()> {
    while !poll(&[fd], None)?[0] {}
    Ok(())
}

pub fn pause(time: Duration) -> Result<()> {
    let until = Instant::now() + time;
    while Instant::now() < until {
        poll(&[], Some(until))?;
    }
    check()
}
