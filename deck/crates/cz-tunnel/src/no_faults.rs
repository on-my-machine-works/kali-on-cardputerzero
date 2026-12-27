//! A simulated network where every command works. `faults.rs` has the one that breaks.

use std::path::Path;

use super::device::Device;
use super::error::Result;

pub fn is_unprivileged(_: &Device) -> bool {
    false
}

pub fn is_denied(_: &Device, _: &str) -> bool {
    false
}

pub fn is_missing_link(_: &Device, _: &str) -> bool {
    false
}

pub fn write(_: &Device, _: &Path) -> Result<()> {
    Ok(())
}

pub fn refuses(_: &Device, _: &str) -> bool {
    false
}

pub fn before(_: &Device, _: &[&str]) -> Result<()> {
    Ok(())
}

pub fn after(_: &Device, _: &[&str], _: Option<&str>) {}

pub fn table(_: &Device) -> Option<String> {
    None
}

pub fn rule_priorities(_: &Device, _: &str) -> Vec<u32> {
    Vec::new()
}

pub fn routes(_: &Device, _: &str, _: &str, _: &str) -> Vec<Vec<String>> {
    Vec::new()
}

pub fn resolve(_: &Device, _: &str) -> Option<Result<String>> {
    None
}

pub fn start_unit(_: &Device, _: &str, _: &str) -> Result<()> {
    Ok(())
}

pub fn watcher_ended(_: &Device) {}

pub fn stop_unit(_: &Device, _: &str) {}

pub fn is_active(_: &Device, _: &str) -> bool {
    true
}

pub fn reconcile_as_root(_: &Device) -> bool {
    false
}
