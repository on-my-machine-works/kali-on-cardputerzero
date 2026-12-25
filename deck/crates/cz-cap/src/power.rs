//! The one way to switch the 14-pin header on and off.
//!
//! While its 5 V rises, a Cap disturbs the data lines that it shares with the display. A command
//! for the display that is sent 4 to 13 ms after the switch can arrive broken, and about one in 10
//! of them stopped the display. So `rail_on` keeps the bus quiet for that time, and `lcd` checks
//! the display after it.
//!
//! The Cap CC1101 + NFC shares `SPI0` with the display. While its 5 V is on and `GPIO26` is low,
//! its chips have no supply and load the lines of the display, and the picture goes blank or
//! inverted. So the 5 V goes first, and `GPIO26` follows after the rail has fallen.
//!
//! `GPIO22`, the select pin of the NFC chip, comes last. It does not go through the level
//! shifters, and the driver of `/dev/spidev0.2` holds it at 3.3 V. That sends 18 mA into a Cap
//! without power.
//!
//! Flipper Zero Unleashed has its own copy of this order, of the pin handling and of `bus`, in
//! `emulation/cz-unleashed/src/cap.rs`. Change both together.

use std::fs;
use std::io;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crate::gnss::real_hardware;
use crate::io::{GpioLine, LineMode, Spi, SPI_NO_CS};
use crate::pins::{GPIO_CC1101_POWER_EN, GPIO_NFC_CS2, SPI_CAP_MESSAGES, SPI_CAP_PRIMARY};
use crate::sysfs::unload_nfc_spidev;

/// The 5 V of the Cap is gone 2.4 ms after the switch.
pub(crate) const RAIL_FALL: Duration = Duration::from_millis(20);
/// Longer than the 5 V rises, and shorter than the wait for the chips after it.
const QUIET: Duration = Duration::from_millis(20);
/// A full picture takes 38 ms.
const PICTURE: Duration = Duration::from_millis(60);

trait Header {
    fn rail_off(&mut self) -> io::Result<()>;
    fn wait(&mut self);
    /// Stops driving `GPIO26`, and does not pull it low: the Cap ties it to its own 5 V.
    fn release_power_en(&mut self);
    fn release_nfc_select(&mut self);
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

    fn release_nfc_select(&mut self) {
        if real_hardware() {
            release_nfc_select();
        }
    }
}

/// Switches the 5 V on while the display gets no data. Returns the time of the switch.
pub(crate) fn rail_on(ext_5v: &Path) -> io::Result<Instant> {
    let switch = || fs::write(ext_5v, "1").map(|()| Instant::now());
    if !real_hardware() {
        return switch();
    }
    let Ok(spi) = Spi::open(SPI_CAP_PRIMARY, SPI_NO_CS, 4_000_000) else {
        return switch();
    };
    let messages = || fs::read_to_string(SPI_CAP_MESSAGES).ok();
    let before = messages();
    let switched = thread::scope(|s| {
        s.spawn(|| spi.hold_bus(QUIET));
        // A piece of a picture that is on its way comes first.
        let start = Instant::now();
        while before.is_some() && messages() == before && start.elapsed() < PICTURE {
            thread::sleep(Duration::from_micros(300));
        }
        switch()
    });
    // The device keeps its mode for the next program.
    let _ = Spi::open(SPI_CAP_PRIMARY, 0, 4_000_000);
    switched
}

/// Pulls the select pin of the NFC chip up, for a header that gets power. The Cap has no resistor
/// on it, and a chip that is selected takes the data of the display as commands. On a LoRa Cap the
/// pin is an output of the radio, so it is only pulled and not driven. With `/dev/spidev0.2`
/// loaded, its driver holds the pin and this does nothing.
pub(crate) fn raise_nfc_select() {
    let _ = GpioLine::request(GPIO_NFC_CS2, LineMode::InputPullUp, "cz-cap-select");
}

/// The pin keeps its level when the driver lets go of it, so it is made an input after that.
pub(crate) fn release_nfc_select() {
    unload_nfc_spidev();
    let _ = GpioLine::request(GPIO_NFC_CS2, LineMode::InputPullDown, "cz-cap-release");
}

fn switch_off(header: &mut impl Header) -> io::Result<()> {
    let off = header.rail_off();
    header.wait();
    header.release_power_en();
    header.release_nfc_select();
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

        fn release_nfc_select(&mut self) {
            self.steps.push("GPIO22 released");
        }
    }

    #[test]
    fn the_rail_falls_before_the_pins_are_released() {
        for rail_error in [false, true] {
            let mut header = Recorder {
                steps: Vec::new(),
                rail_error,
            };
            assert_eq!(switch_off(&mut header).is_err(), rail_error);
            assert_eq!(
                header.steps,
                [
                    "ext_5v_out off",
                    "wait",
                    "GPIO26 released",
                    "GPIO22 released"
                ]
            );
        }
    }
}
