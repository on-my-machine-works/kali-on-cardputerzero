//! Whether `i2c-1` works, the CardputerZero's bus for the keyboard, the fuel gauge and
//! the chip behind the backlight and the 5V rails.
//!
//! A Cap or a Grove cable can hold one of its two wires low. With the clock low every
//! transfer takes a second or more to fail, and with the data line low every read gives
//! zeros and no error. So nothing here belongs on the render loop.

use std::fmt;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;
use std::thread;
use std::time::{Duration, Instant};

const BUS: &str = "/dev/i2c-1";
const I2C_SLAVE_FORCE: u32 = 0x0706;
const I2C_SMBUS: u32 = 0x0720;
const KEYPAD: libc::c_ulong = 0x34;
/// The keyboard controller's configuration register, 0x19 once its driver has started.
/// Reading it takes no key event from the driver.
const KEYPAD_CFG: u8 = 0x01;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// A transfer fails, after a second when the clock is held low.
    Scl,
    /// The data line is held low.
    Sda,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Scl => "i2c-1 SCL stuck / timeout",
            Self::Sda => "i2c-1 SDA held low",
        })
    }
}

/// `struct i2c_smbus_ioctl_data`.
#[repr(C)]
struct SmbusCall {
    read: u8,
    command: u8,
    size: u32,
    data: *mut u8,
}

fn read_keypad(bus: &impl AsRawFd) -> io::Result<u8> {
    const BYTE_DATA: u32 = 2;
    // `union i2c_smbus_data`.
    let mut data = [0u8; 34];
    let mut call =
        SmbusCall { read: 1, command: KEYPAD_CFG, size: BYTE_DATA, data: data.as_mut_ptr() };
    // SAFETY: `call` and `data` outlive the ioctl.
    if unsafe { libc::ioctl(bus.as_raw_fd(), I2C_SMBUS as _, &mut call) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(data[0])
}

fn classify(answer: &io::Result<u8>) -> Option<Fault> {
    match answer {
        Ok(0x00) => Some(Fault::Sda),
        Ok(0xFF) | Err(_) => Some(Fault::Scl),
        Ok(_) => None,
    }
}

/// What is wrong with the bus: 0.6 ms when nothing is, a second or more with the clock
/// held low. `None` too where there is no such bus.
pub fn fault() -> Option<Fault> {
    let bus = OpenOptions::new().read(true).write(true).open(BUS).ok()?;
    // SAFETY: the address goes by value. The keyboard's driver owns it, hence "force".
    if unsafe { libc::ioctl(bus.as_raw_fd(), I2C_SLAVE_FORCE as _, KEYPAD) } < 0 {
        return None;
    }
    let started = Instant::now();
    let first = classify(&read_keypad(&bus))?;
    if started.elapsed() > Duration::from_millis(100) {
        return Some(first);
    }
    // One bad read is no fault.
    thread::sleep(Duration::from_millis(5));
    classify(&read_keypad(&bus))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_register_tells_the_two_faults_apart() {
        assert_eq!(classify(&Ok(0x19)), None);
        assert_eq!(classify(&Ok(0x00)), Some(Fault::Sda));
        assert_eq!(classify(&Ok(0xFF)), Some(Fault::Scl));
        for errno in [libc::ETIMEDOUT, libc::EREMOTEIO] {
            assert_eq!(classify(&Err(io::Error::from_raw_os_error(errno))), Some(Fault::Scl));
        }
    }
}
