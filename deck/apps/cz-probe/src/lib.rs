//! Minimal multicall stub for `cz-probe`.

pub mod arb;
pub mod i2c;
pub mod save;
pub mod uart;

pub const APP: &str = "cz-probe";

pub fn cli(_args: &[String]) -> Option<i32> {
    None
}

pub fn run() -> Result<(), slint::PlatformError> {
    eprintln!("cz-probe: not yet configured");
    Ok(())
}
