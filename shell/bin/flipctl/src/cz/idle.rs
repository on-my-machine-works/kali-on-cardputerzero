//! The idle screen's soft keys: the five keys under the panel, what is drawn over
//! each and what pressing it does. One table holds both, so a label cannot say one
//! thing while its key does another.

use flipper_ui::key::FlipperKey;

/// What an idle soft key opens.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// The Wi-Fi screen.
    Wifi,
    /// The main menu.
    Menu,
    /// A terminal, full screen.
    Terminal,
    /// The System Monitor app, or System info without it.
    SysMon,
    /// The Kali Arsenal menu.
    Kali,
}

/// The idle soft row, left to right as [`FlipperKey::SOFT_ROW`]: the label over
/// each key and what it opens.
pub const KEYS: [(&str, Act); 5] = [
    ("WiFi", Act::Wifi),
    ("Menu", Act::Menu),
    ("Term", Act::Terminal),
    ("SysMon", Act::SysMon),
    ("Kali", Act::Kali),
];

/// The labels drawn over the idle soft keys.
pub fn labels() -> [&'static str; 5] {
    KEYS.map(|(label, _)| label)
}

/// What `key` opens from the idle screen. `None` for a key off the soft row.
pub fn act(key: FlipperKey) -> Option<Act> {
    FlipperKey::SOFT_ROW.iter().position(|k| *k == key).map(|i| KEYS[i].1)
}

/// The terminal to start: `cz-term`, or by its older name on an image that has
/// only that.
pub fn terminal(exists: impl Fn(&str) -> bool) -> &'static str {
    const TERM: &str = "/usr/bin/cz-term";
    if exists(TERM) {
        TERM
    } else {
        "/usr/bin/cz-flipper-term"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_key_does_what_its_label_says() {
        let by_label = |want: &str| {
            let i = KEYS.iter().position(|(l, _)| *l == want).expect(want);
            act(FlipperKey::SOFT_ROW[i])
        };
        assert_eq!(by_label("WiFi"), Some(Act::Wifi));
        assert_eq!(by_label("Menu"), Some(Act::Menu));
        assert_eq!(by_label("Term"), Some(Act::Terminal));
        assert_eq!(by_label("SysMon"), Some(Act::SysMon));
        assert_eq!(by_label("Kali"), Some(Act::Kali));
    }

    /// The physical keys 4 to 8, as the keypad sends them.
    #[test]
    fn the_keys_left_to_right() {
        assert_eq!(act(FlipperKey::Escape), Some(Act::Wifi));
        assert_eq!(act(FlipperKey::View), Some(Act::Menu));
        assert_eq!(act(FlipperKey::Power), Some(Act::Terminal));
        assert_eq!(act(FlipperKey::Edit), Some(Act::SysMon));
        assert_eq!(act(FlipperKey::Run), Some(Act::Kali));
        assert_eq!(labels(), ["WiFi", "Menu", "Term", "SysMon", "Kali"]);
    }

    #[test]
    fn keys_off_the_soft_row_open_nothing() {
        for key in [FlipperKey::Ok, FlipperKey::Up, FlipperKey::Back, FlipperKey::AppSwitch] {
            assert_eq!(act(key), None, "{key:?}");
        }
    }

    #[test]
    fn the_terminal_falls_back_to_its_older_name() {
        assert_eq!(terminal(|_| true), "/usr/bin/cz-term");
        assert_eq!(terminal(|_| false), "/usr/bin/cz-flipper-term");
    }
}
