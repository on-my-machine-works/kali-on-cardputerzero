//! Minimal multicall stub for `cz-radio`.

pub mod hw;
pub mod ism;
pub mod save;
pub mod state;
pub mod sweep;
pub mod tcp;

pub use state::APP;

pub fn cli(_args: &[String]) -> Option<i32> {
    None
}

pub fn run() -> Result<(), slint::PlatformError> {
    eprintln!("cz-radio: not yet configured");
    Ok(())
}
