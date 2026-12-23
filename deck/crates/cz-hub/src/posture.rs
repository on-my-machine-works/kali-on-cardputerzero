//! The network posture that `cz-stealth` sets: Off, Stealth or Passive.
//!
//! Stealth hides the device from the network. Its apps still transmit when you tell
//! them to. Passive is Stealth, and the apps do not transmit or probe at all.

use std::path::PathBuf;

pub const FILE: &str = "/etc/default/cz-stealth";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Posture {
    #[default]
    Off,
    Stealth,
    Passive,
}

impl Posture {
    /// Hidden from the network: Stealth and Passive.
    pub fn stealth(self) -> bool {
        self != Posture::Off
    }

    /// No app may transmit or probe: Passive only.
    pub fn passive(self) -> bool {
        self == Posture::Passive
    }
}

/// The file as `cz-stealth` reads it: the last value of a key counts, and Passive is
/// `PASSIVE_MODE=on` on top of `STEALTH_MODE=on`.
pub fn parse(text: &str) -> Posture {
    let get = |key: &str| {
        text.lines()
            .rev()
            .find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))
            .map_or("", |v| v.trim().trim_matches(['"', '\'']))
    };
    match get("STEALTH_MODE") {
        "on" | "stealth" if get("PASSIVE_MODE") == "on" => Posture::Passive,
        "on" | "stealth" => Posture::Stealth,
        "passive" => Posture::Passive,
        _ => Posture::Off,
    }
}

/// The posture now. The file is small, so read it each time it matters.
/// `CZ_STEALTH=off|stealth|passive` and `CZ_STEALTH_FILE=/path` override it.
pub fn current() -> Posture {
    match std::env::var("CZ_STEALTH")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "on" | "yes" | "true" | "stealth" => return Posture::Stealth,
        "passive" => return Posture::Passive,
        "0" | "off" | "no" | "false" => return Posture::Off,
        _ => {}
    }
    let path = std::env::var_os("CZ_STEALTH_FILE")
        .filter(|p| !p.is_empty())
        .map_or_else(|| PathBuf::from(FILE), PathBuf::from);
    std::fs::read_to_string(path).map_or(Posture::Off, |text| parse(&text))
}

/// True in Stealth and in Passive.
pub fn stealth_enabled() -> bool {
    current().stealth()
}

/// True in Passive only.
pub fn passive_enabled() -> bool {
    current().passive()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_file_cz_stealth_writes() {
        for (text, want) in [
            ("", Posture::Off),
            ("STEALTH_MODE=off\nPASSIVE_MODE=off\n", Posture::Off),
            ("STEALTH_MODE=on\nPASSIVE_MODE=off\n", Posture::Stealth),
            ("STEALTH_MODE=on\nPASSIVE_MODE=on\n", Posture::Passive),
            // Written by an older release, or by hand.
            ("# x\nSTEALTH_MODE=on\n", Posture::Stealth),
            ("STEALTH_MODE=\"on\"", Posture::Stealth),
            ("STEALTH_MODE='passive'", Posture::Passive),
            ("STEALTH_MODE=off\nPASSIVE_MODE=on\n", Posture::Off),
            ("STEALTH_MODE=on\nSTEALTH_MODE=off", Posture::Off),
            ("# STEALTH_MODE=on\n", Posture::Off),
        ] {
            assert_eq!(parse(text), want, "{text:?}");
        }
    }

    #[test]
    fn only_passive_locks_and_both_hide() {
        let all = [Posture::Off, Posture::Stealth, Posture::Passive];
        assert_eq!(all.map(Posture::stealth), [false, true, true]);
        assert_eq!(all.map(Posture::passive), [false, false, true]);
    }
}
