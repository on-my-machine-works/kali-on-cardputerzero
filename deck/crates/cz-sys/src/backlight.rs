//! `cz-sys backlight-off-level`: with brightness 0, the LCD must be dark.
//!
//! The backlight is on line 9 of the M5IOE1 chip. Lines count from 0 and the pins of the chip from
//! 1, so this is pin `PYG10_BL_PWM`. At brightness 0 the PWM driver stops, and the
//! level of the GPIO line counts. That is high after power-on, which means full brightness. The
//! shell sets the level when it first changes the brightness. A card from the installer also has
//! a drop-in for `czctl.service` that does it before the shell starts.

use std::fs::File;
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

use cz_os::{files, out};

const CHIP: &[u8] = b"m5ioe1\0";
const LINE: u32 = 9;
const CONSUMER: &[u8] = b"czctl-bl-off";
const OUTPUT: u64 = 1 << 3;
const OUTPUT_VALUES: u32 = 2;
/// The driver of the chip can come after the shell starts.
const TRIES: u32 = 30;
const BETWEEN: Duration = Duration::from_millis(100);

/// `struct gpiochip_info` of `<linux/gpio.h>`, and below the ones with `gpio_v2_line_` names.
#[repr(C)]
#[derive(Default)]
struct ChipInfo {
    name: [u8; 32],
    label: [u8; 32],
    lines: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Attribute {
    id: u32,
    padding: u32,
    value: u64,
    mask: u64,
}

#[repr(C)]
struct LineRequest {
    offsets: [u32; 64],
    consumer: [u8; 32],
    flags: u64,
    num_attrs: u32,
    padding: [u32; 5],
    attrs: [Attribute; 10],
    num_lines: u32,
    event_buffer_size: u32,
    more_padding: [u32; 5],
    fd: i32,
}

#[repr(C)]
struct Values {
    bits: u64,
    mask: u64,
}

const GET_CHIP_INFO: u32 = ioc(2, 0x01, size_of::<ChipInfo>());
const GET_LINE: u32 = ioc(3, 0x07, size_of::<LineRequest>());
const SET_VALUES: u32 = ioc(3, 0x0F, size_of::<Values>());

const fn ioc(direction: u32, number: u32, size: usize) -> u32 {
    direction << 30 | (size as u32) << 16 | 0xB4 << 8 | number
}

/// A card without the chip is no error.
pub fn run(mut args: std::env::ArgsOs) -> ExitCode {
    if args.next().is_some() {
        out::error("Usage: cz-sys backlight-off-level");
        return super::WRONG_USAGE.into();
    }
    for turn in 1..=TRIES {
        match set_low(Path::new("/dev")) {
            Ok(true) => break,
            Err(e) if turn == TRIES || e.raw_os_error() == Some(libc::EBUSY) => {
                out::error(format!("cz-sys: the backlight line: {}", cz_os::plain(&e)));
                break;
            }
            _ => sleep(BETWEEN),
        }
    }
    ExitCode::SUCCESS
}

/// False when there is no such chip.
fn set_low(dev: &Path) -> Result<bool> {
    for path in files::names_in(dev) {
        let name = path.file_name().unwrap_or_default().as_encoded_bytes();
        if !name.starts_with(b"gpiochip") {
            continue;
        }
        let Ok(chip) = File::open(&path) else {
            continue;
        };
        let mut info = ChipInfo::default();
        if call(chip.as_raw_fd(), GET_CHIP_INFO, &mut info).is_ok() && info.label.starts_with(CHIP)
        {
            return request_low(&chip).map(|()| true);
        }
    }
    Ok(false)
}

/// The chip keeps the level when the line is free again.
fn request_low(chip: &File) -> Result<()> {
    let mut request = LineRequest {
        offsets: [0; 64],
        consumer: [0; 32],
        flags: OUTPUT,
        num_attrs: 1,
        padding: [0; 5],
        attrs: [Attribute::default(); 10],
        num_lines: 1,
        event_buffer_size: 0,
        more_padding: [0; 5],
        fd: -1,
    };
    request.offsets[0] = LINE;
    request.consumer[..CONSUMER.len()].copy_from_slice(CONSUMER);
    request.attrs[0] = Attribute {
        id: OUTPUT_VALUES,
        padding: 0,
        value: 0,
        mask: 1,
    };
    call(chip.as_raw_fd(), GET_LINE, &mut request)?;
    // SAFETY: the kernel made this descriptor for us, and it has no other owner.
    let line = unsafe { OwnedFd::from_raw_fd(request.fd) };
    call(
        line.as_raw_fd(),
        SET_VALUES,
        &mut Values { bits: 0, mask: 1 },
    )
}

fn call<T>(fd: RawFd, request: u32, value: &mut T) -> Result<()> {
    // SAFETY: `request` has the size of `T` in it, so the kernel stays inside of `value`.
    match unsafe { libc::ioctl(fd, request as _, value) } {
        0 => Ok(()),
        _ => Err(Error::last_os_error()),
    }
}

#[cfg(test)]
mod tests {
    use std::mem::offset_of;

    use super::*;

    #[test]
    fn the_requests_are_the_ones_of_the_kernel() {
        assert_eq!(GET_CHIP_INFO, 0x8044_B401);
        assert_eq!(GET_LINE, 0xC250_B407);
        assert_eq!(SET_VALUES, 0xC010_B40F);
        let places = [
            offset_of!(ChipInfo, label),
            offset_of!(LineRequest, consumer),
            offset_of!(LineRequest, flags),
            offset_of!(LineRequest, num_attrs),
            offset_of!(LineRequest, attrs),
            offset_of!(LineRequest, num_lines),
            offset_of!(LineRequest, fd),
            offset_of!(Attribute, value),
            offset_of!(Attribute, mask),
        ];
        let wanted = [32, 256, 288, 296, 320, 560, 588, 8, 16]; // not-a-panel-dimension
        assert_eq!(places, wanted);
    }

    #[test]
    fn a_device_without_the_chip_is_left_alone() {
        let dev = std::env::temp_dir().join(format!("cz-sys-gpio-{}", std::process::id()));
        std::fs::create_dir_all(&dev).unwrap();
        assert!(!set_low(&dev.join("none")).unwrap());
        for name in ["gpiochip0", "gpiochip1", "gpio"] {
            std::fs::write(dev.join(name), "no device").unwrap();
        }
        assert!(!set_low(&dev).unwrap());
        std::fs::remove_dir_all(dev).unwrap();
    }
}
