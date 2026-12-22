//! Minimal multicall stub for `cz-radio`.

pub mod hw;
pub mod ism;
pub mod save;
pub mod sweep;
pub mod tcp;

pub const APP: &str = "cz-radio";

pub fn cli(_args: &[String]) -> Option<i32> {
    None
}

pub fn run() -> Result<(), slint::PlatformError> {
    eprintln!("cz-radio: not yet configured");
    Ok(())
}
