//! Minimal multicall stub for `cz-probe`.

pub mod arb;
pub mod i2c;
pub mod save;
pub mod state;
pub mod uart;

pub use state::APP;

pub fn cli(_args: &[String]) -> Option<i32> {
    None
}

pub fn run() -> Result<(), slint::PlatformError> {
    eprintln!("cz-probe: not yet configured");
    Ok(())
}
