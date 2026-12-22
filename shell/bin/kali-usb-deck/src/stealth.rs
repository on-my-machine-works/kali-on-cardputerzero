//! Stealth Mode (`cz-stealth on`), read the way the `cz-deck` apps read it. One small
//! file, so it is read each time it matters rather than remembered.

use std::path::PathBuf;

/// What a locked soft key and state say.
pub const LOCKED: &str = "[LOCKED]";
/// Why an action was refused.
pub const WHY: &str = "Stealth Mode on: radio locked";

fn parse(text: &str) -> bool {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("STEALTH_MODE="))
        .next_back()
        .is_some_and(|v| v.trim().trim_matches(['"', '\'']) == "on")
}

/// Whether Stealth Mode is on now. `CZ_STEALTH=on|off` and `CZ_STEALTH_FILE=path`
/// override the system's file.
pub fn active() -> bool {
    match std::env::var("CZ_STEALTH").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => return true,
        "0" | "off" | "no" | "false" => return false,
        _ => {}
    }
    let path = std::env::var_os("CZ_STEALTH_FILE")
        .map_or_else(|| PathBuf::from("/etc/default/cz-stealth"), PathBuf::from);
    std::fs::read_to_string(path).is_ok_and(|text| parse(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_file_cz_stealth_writes() {
        assert!(parse("# on | off\nSTEALTH_MODE=on\n"));
        assert!(parse("STEALTH_MODE=\"on\""));
        assert!(!parse("STEALTH_MODE=on\nSTEALTH_MODE=off\n"));
        assert!(!parse("# STEALTH_MODE=on\n"));
        assert!(!parse(""));
    }
}
