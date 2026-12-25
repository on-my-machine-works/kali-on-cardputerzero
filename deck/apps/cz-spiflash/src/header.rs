//! The 14-pin header, for a flash chip on its SPI pins.
//!
//! These pins are on the SPI bus of the display, behind level shifters that have power only while
//! `ext_5v_out` is on. The display has chip select 0, and the kernel keeps the two apart. The
//! header has chip select 1, the one that the radio of a Cap uses. So a run holds `cz-cap.lock`,
//! as the Cap apps do.

use std::io::ErrorKind;

use cz_cap::CapSession;

pub use cz_cap::pins::SPI_CAP_PRIMARY as DEVICE;

/// Whether to use the header: a recorded run does not, unless a test has a fake one.
pub fn in_use() -> bool {
    !cz_runner::fixture_mode()
        || std::env::var_os("CZ_CAP_SYSFS_ROOT").is_some_and(|s| !s.is_empty())
}

/// Locks the header and turns its rail on. A drop of the session gives both back.
pub fn connect() -> Result<CapSession, String> {
    let mut session = CapSession::acquire_for(crate::APP, "flash").map_err(|e| {
        if e.kind() != ErrorKind::WouldBlock {
            return format!("Header lock: {e}");
        }
        let owner = cz_cap::lock_status().owner;
        format!(
            "Header in use by {}",
            owner.map_or("another app".into(), |o| o.app)
        )
    })?;
    session
        .enable_ext_5v(true)
        .map_err(|e| format!("EXT 5V Rail: {e}"))?;
    // A radio on this chip select would answer in place of a flash chip.
    if cz_cap::lora1262_expander_present() {
        return Err("Cap LoRa-1262 is on the header".into());
    }
    if cz_cap::cc1101_present(&mut session).map_err(|e| format!("Cap check: {e}"))? {
        return Err("CC1101 + NFC Cap is on the header".into());
    }
    Ok(session)
}
