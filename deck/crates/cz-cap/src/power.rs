//! The one way to switch the 14-pin header off.
//!
//! The Cap CC1101 + NFC shares `SPI0` with the display. While its 5 V is on and `GPIO26` is low,
//! its chips have no supply and load the lines of the display, and the picture goes blank or
//! inverted. So the 5 V goes first, and `GPIO26` follows after the rail has fallen.

use std::fs;
use std::io;
use std::path::Path;
use std::thread;
use std::time::Duration;

use crate::gnss::real_hardware;
use crate::io::{GpioLine, LineMode};
use crate::pins::GPIO_CC1101_POWER_EN;

/// The 5 V of the Cap is gone 2.4 ms after the switch.
pub(crate) const RAIL_FALL: Duration = Duration::from_millis(20);

trait Header {
    fn rail_off(&mut self) -> io::Result<()>;
    fn wait(&mut self);
    /// Stops driving `GPIO26`, and does not pull it low: the Cap ties it to its own 5 V.
    fn release_power_en(&mut self);
}

struct Pins<'a> {
    ext_5v: &'a Path,
    power_en: Option<GpioLine>,
}

impl Header for Pins<'_> {
    fn rail_off(&mut self) -> io::Result<()> {
        fs::write(self.ext_5v, "0")
    }

    fn wait(&mut self) {
        thread::sleep(RAIL_FALL);
    }

    fn release_power_en(&mut self) {
        match self.power_en.take() {
            Some(line) => {
                let _ = line.make_input();
            }
            // A program that ended without a release leaves the pin driven.
            None if real_hardware() => {
                let _ = GpioLine::request(GPIO_CC1101_POWER_EN, LineMode::Input, "cz-cap-release");
            }
            None => {}
        }
    }
}

fn switch_off(header: &mut impl Header) -> io::Result<()> {
    let off = header.rail_off();
    header.wait();
    header.release_power_en();
    off
}

/// For the holder of the Cap lock only. `power_en` is `GPIO26` when the caller drives it. With a
/// blocked `i2c-1` the write takes seconds and the rail stays on, because its switch is a chip on
/// that bus. `GPIO26` as an input is safe then too.
pub(crate) fn power_down(ext_5v: &Path, power_en: Option<GpioLine>) -> io::Result<()> {
    switch_off(&mut Pins { ext_5v, power_en })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Recorder {
        steps: Vec<&'static str>,
        rail_error: bool,
    }

    impl Header for Recorder {
        fn rail_off(&mut self) -> io::Result<()> {
            self.steps.push("ext_5v_out off");
            if self.rail_error {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            Ok(())
        }

        fn wait(&mut self) {
            self.steps.push("wait");
        }

        fn release_power_en(&mut self) {
            self.steps.push("GPIO26 released");
        }
    }

    #[test]
    fn the_rail_falls_before_gpio26_is_released() {
        for rail_error in [false, true] {
            let mut header = Recorder {
                steps: Vec::new(),
                rail_error,
            };
            assert_eq!(switch_off(&mut header).is_err(), rail_error);
            assert_eq!(header.steps, ["ext_5v_out off", "wait", "GPIO26 released"]);
        }
    }
}
