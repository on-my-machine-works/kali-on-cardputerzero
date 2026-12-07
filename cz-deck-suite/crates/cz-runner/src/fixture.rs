//! `CZ_FIXTURE_DIR`: deterministic replay of recorded CLI output.
//!
//! When the variable is set, a [`Spec`](crate::Spec) with a fixture name is
//! never executed: its fixture file's lines are emitted as stdout events
//! (optionally paced, to exercise live-update paths), followed by a clean
//! exit. A spec without a fixture fails with exit code 127 so a test can
//! never silently touch the network.

use std::path::PathBuf;

/// The fixture directory, when fixture mode is on.
pub fn fixture_dir() -> Option<PathBuf> {
    let d = std::env::var_os("CZ_FIXTURE_DIR").filter(|d| !d.is_empty())?;
    let p = PathBuf::from(d);
    if p.is_absolute() {
        return Some(p);
    }
    // Relative paths are resolved against the cwd, then the workspace root
    // (cargo runs tests from each crate's directory).
    if p.exists() {
        return Some(p);
    }
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(&p);
    if ws.exists() {
        return Some(ws);
    }
    Some(p)
}

pub fn fixture_mode() -> bool {
    fixture_dir().is_some()
}

/// Full path of a named fixture.
pub fn fixture_path(name: &str) -> Option<PathBuf> {
    fixture_dir().map(|d| d.join(name))
}

/// Read a fixture file to a string (tests and app-side parsers).
pub fn read_fixture(name: &str) -> std::io::Result<String> {
    let p = fixture_path(name).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures").join(name));
    std::fs::read_to_string(p)
}

/// Default replay pacing between lines (`CZ_FIXTURE_PACE_MS`, default 0).
pub fn default_pace() -> std::time::Duration {
    std::time::Duration::from_millis(
        std::env::var("CZ_FIXTURE_PACE_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0),
    )
}
