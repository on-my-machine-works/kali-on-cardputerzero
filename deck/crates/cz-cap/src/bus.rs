//! Whether `i2c-1`, the bus of the keyboard, still works.
//!
//! The 14-pin header and the Grove port of a Cap are on the same two wires as the keyboard
//! controller and the chip that switches the rails and the backlight. They reach those wires as
//! soon as `ext_5v_out` is on, so a fault on a Cap stops every key without a message.
//!
//! The check reads one configuration register of the keyboard controller. It writes nothing, and
//! it stays away from the registers that take a key event from the driver.
//!
//! `check_bus` in `emulation/cz-unleashed/src/cap.rs` is a copy of this check. Change both together.

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::gnss::real_hardware;
use crate::io::SmbusDev;
use crate::pins::I2C_BUS;
use crate::sysfs::sysfs_root;

const KEYPAD_ADDR: u16 = 0x34;
/// The driver writes 0x19 to it at boot.
const KEYPAD_CFG: u8 = 0x01;
/// A transfer takes 0.6 ms, and the kernel gives up on a blocked one after a second.
const TIMED_OUT: Duration = Duration::from_millis(100);
/// A rail that comes up can disturb one read.
const RECHECK: Duration = Duration::from_millis(5);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BusFault {
    /// The transfer failed. With SCL held low it ends after about a second.
    SclStuckOrTimeout,
    /// Every read gives zeros and no error.
    SdaStuckLow,
}

impl BusFault {
    /// The fault behind an error of a `CapSession`.
    pub fn of(err: &io::Error) -> Option<Self> {
        err.get_ref()?.downcast_ref::<Self>().copied()
    }
}

impl fmt::Display for BusFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SclStuckOrTimeout => "i2c-1 SCL stuck / timeout",
            Self::SdaStuckLow => "i2c-1 SDA held low",
        })
    }
}

impl std::error::Error for BusFault {}

impl From<BusFault> for io::Error {
    fn from(fault: BusFault) -> Self {
        Self::other(fault)
    }
}

static FAILED: AtomicBool = AtomicBool::new(false);
static RUNNING: Mutex<Option<Instant>> = Mutex::new(None);

fn running() -> std::sync::MutexGuard<'static, Option<Instant>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the last check failed, or one hangs now. It does not touch the bus.
pub(crate) fn bus_blocked() -> bool {
    FAILED.load(Ordering::Acquire) || running().is_some_and(|start| start.elapsed() >= TIMED_OUT)
}

/// Reads the keyboard controller. A bus that this process may not open counts as healthy, because
/// nothing is known about it.
pub fn check_bus() -> Result<(), BusFault> {
    *running() = Some(Instant::now());
    let state = read_keypad();
    FAILED.store(state.is_err(), Ordering::Release);
    *running() = None;
    state
}

fn read_keypad() -> Result<(), BusFault> {
    if !real_hardware() {
        return check_with(fake_read);
    }
    let Ok(dev) = SmbusDev::open(I2C_BUS) else {
        return Ok(());
    };
    // The keyboard driver owns the address.
    if dev.select_forced(KEYPAD_ADDR).is_err() {
        return Ok(());
    }
    check_with(|| dev.read_byte_data(KEYPAD_CFG))
}

fn check_with(mut read: impl FnMut() -> io::Result<u8>) -> Result<(), BusFault> {
    let started = Instant::now();
    let first = classify(&read());
    if first.is_ok() || started.elapsed() >= TIMED_OUT {
        return first;
    }
    thread::sleep(RECHECK);
    classify(&read())
}

fn classify(answer: &io::Result<u8>) -> Result<(), BusFault> {
    match answer {
        Ok(0x00) => Err(BusFault::SdaStuckLow),
        Ok(0xFF) | Err(_) => Err(BusFault::SclStuckOrTimeout),
        Ok(_) => Ok(()),
    }
}

/// In a fake tree the file `dev/i2c-1` holds the answer: a number, or `timeout`.
fn fake_read() -> io::Result<u8> {
    let Ok(text) = std::fs::read_to_string(sysfs_root().join("dev/i2c-1")) else {
        return Ok(0x19);
    };
    text.trim()
        .parse()
        .map_err(|_| io::Error::from_raw_os_error(libc::ETIMEDOUT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn tells_a_blocked_clock_from_a_blocked_data_line() {
        let errno = |n| move || Err(io::Error::from_raw_os_error(n));
        assert_eq!(check_with(|| Ok(0x19)), Ok(()));
        assert_eq!(check_with(|| Ok(0x11)), Ok(()));
        assert_eq!(check_with(|| Ok(0x00)), Err(BusFault::SdaStuckLow));
        assert_eq!(check_with(|| Ok(0xFF)), Err(BusFault::SclStuckOrTimeout));
        assert_eq!(
            check_with(errno(libc::ETIMEDOUT)),
            Err(BusFault::SclStuckOrTimeout)
        );
        assert_eq!(
            check_with(errno(libc::EREMOTEIO)),
            Err(BusFault::SclStuckOrTimeout)
        );
    }

    #[test]
    fn one_bad_read_is_not_a_fault_and_a_timeout_is_not_repeated() {
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Ok(if reads.get() == 1 { 0x00 } else { 0x19 })
        };
        assert_eq!(check_with(read), Ok(()));
        assert_eq!(reads.get(), 2);

        reads.set(0);
        let slow = || {
            reads.set(reads.get() + 1);
            thread::sleep(TIMED_OUT);
            Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
        };
        assert_eq!(check_with(slow), Err(BusFault::SclStuckOrTimeout));
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn an_error_keeps_its_fault() {
        let err = io::Error::from(BusFault::SdaStuckLow);
        assert_eq!(BusFault::of(&err), Some(BusFault::SdaStuckLow));
        assert_eq!(err.to_string(), "i2c-1 SDA held low");
        assert_eq!(BusFault::of(&io::Error::other("no CC1101")), None);
        assert_eq!(
            BusFault::of(&io::Error::from_raw_os_error(libc::ETIMEDOUT)),
            None
        );
    }
}
