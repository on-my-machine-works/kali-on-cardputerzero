use super::form::{self, Action, Form, Input};
use super::trial::{How, Trial};
use super::{card_kv, drow, metric, DetailRow, DetailView, Details};
use crate::FlipperKey as Key;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Default,
    Random,
    Stable,
    Custom,
}

const MODES: [Mode; 4] = [Mode::Default, Mode::Random, Mode::Stable, Mode::Custom];

impl Mode {
    fn of(saved: &str) -> Self {
        match saved {
            "random" => Self::Random,
            "stable" | "stable-ssid" => Self::Stable,
            _ if parse(saved).is_some() => Self::Custom,
            _ => Self::Default,
        }
    }

    fn label(self, wired: bool) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Random => "Random",
            Self::Stable if wired => "Per Port",
            Self::Stable => "Per Network",
            Self::Custom => "Custom",
        }
    }

    fn about(self, wired: bool) -> &'static str {
        match self {
            Self::Default => "The built-in address. Random in Stealth.",
            Self::Random => "A new address for each connection.",
            Self::Stable if wired => "One made-up address for this port.",
            Self::Stable => "One made-up address for this network.",
            Self::Custom => "The address that you enter.",
        }
    }
}

fn parse(text: &str) -> Option<String> {
    let digits: String = text.trim().chars().filter(|c| !":-. ".contains(*c)).collect();
    if digits.len() != 12 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let pairs: Vec<_> = (0..12).step_by(2).map(|i| &digits[i..i + 2]).collect();
    Some(pairs.join(":").to_ascii_lowercase())
}

pub(super) fn warning(text: &str) -> &'static str {
    match parse(text) {
        None => "Enter 12 digits: 0-9 and A-F",
        Some(mac) if mac == "00:00:00:00:00:00" => "This address is not usable",
        // An odd one marks a group address, which no single device can have.
        Some(mac) if !"02468ace".contains(&mac[1..2]) => "The second digit must be even",
        _ => "",
    }
}

/// A value that only `nmcli` can set is shown as it is.
pub(super) fn lines(details: &Details) -> Vec<DetailRow> {
    let mode = Mode::of(&details.mac);
    let value = match mode {
        Mode::Default | Mode::Custom if !details.mac.is_empty() => &details.mac,
        _ => mode.label(!details.port.is_empty()),
    };
    let mut lines = vec![card_kv("MAC Address:", value)];
    if details.port.is_empty() && !details.live_mac.is_empty() {
        lines.push(card_kv("In use:", &details.live_mac));
    }
    lines
}

pub struct Editor {
    wired: bool,
    stealth: bool,
    saved: String,
    live: String,
    mode: Mode,
    address: String,
    selected: usize,
    trial: Trial,
}

impl Editor {
    pub fn open(details: &Details, was_active: bool) -> Self {
        Self {
            wired: !details.port.is_empty(),
            stealth: crate::leds::cz::stealth_enabled(),
            saved: details.mac.clone(),
            live: details.live_mac.clone(),
            mode: Mode::of(&details.mac),
            address: parse(&details.mac).unwrap_or_default(),
            selected: 0,
            trial: Trial::new(details, was_active),
        }
    }

    fn setting(&self) -> Result<[String; 2], &'static str> {
        let kind = if self.wired { "802-3-ethernet" } else { "802-11-wireless" };
        let value = match self.mode {
            Mode::Default => "",
            Mode::Random => "random",
            Mode::Stable if self.wired => "stable",
            Mode::Stable => "stable-ssid",
            Mode::Custom => match warning(&self.address) {
                "" => &self.address,
                warning => return Err(warning),
            },
        };
        Ok([format!("{kind}.cloned-mac-address"), value.into()])
    }

    fn apply(&mut self) -> Action {
        match self.setting() {
            Err(warning) => Action::Message(warning.into()),
            Ok([_, value]) if value == self.saved && self.mode != Mode::Random => Action::Cancel,
            Ok(setting) => self.trial.start(How::Reconnect, setting.into()),
        }
    }
}

impl Form for Editor {
    fn title(&self) -> &'static str {
        Input::Mac.label()
    }

    fn view(&self) -> DetailView {
        let mut rows = vec![form::choice("Use", self.mode.label(self.wired))];
        if self.mode == Mode::Custom {
            rows.push(form::input("Address", &self.address, "Required"));
        }
        rows.push(drow(0, metric::WIFI_SECTION_H));
        if !self.live.is_empty() {
            rows.push(card_kv("In use:", &self.live));
        }
        let note = |text: &str| DetailRow { value: text.into(), ..drow(6, metric::WIFI_KV_H) };
        rows.push(note(self.mode.about(self.wired)));
        if self.stealth && matches!(self.mode, Mode::Stable | Mode::Custom) {
            rows.push(note("Stealth does not change this address."));
        }
        form::place(rows)
    }

    fn selected(&self) -> i32 {
        self.selected as i32
    }

    fn set(&mut self, _: Input, value: String) {
        self.address = parse(&value).unwrap_or(value);
    }

    fn key(&mut self, key: Key) -> Action {
        if self.trial.key(key) {
            return Action::Stay;
        }
        let count = if self.mode == Mode::Custom { 2 } else { 1 };
        self.selected = form::step(key, self.selected, count);
        match key {
            Key::Back | Key::Escape => return Action::Cancel,
            Key::Run => return self.apply(),
            Key::Left | Key::Right | Key::Ok if self.selected == 0 => {
                let step = if key == Key::Left { MODES.len() - 1 } else { 1 };
                self.mode = MODES[(self.mode as usize + step) % MODES.len()];
            }
            Key::Ok => return Action::Type(Input::Mac, self.address.clone()),
            _ => {}
        }
        Action::Stay
    }

    fn trial(&self) -> &Trial {
        &self.trial
    }

    fn trial_mut(&mut self) -> &mut Trial {
        &mut self.trial
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse_details;
    use super::*;

    // Without a profile and a port, a trial stops before it runs nmcli.
    fn editor(wired: bool, saved: &str) -> Editor {
        let text = format!("802-11-wireless.cloned-mac-address:{saved}\nipv4.method:auto");
        Editor { wired, ..Editor::open(&parse_details("Home", &text), true) }
    }

    #[test]
    fn typed_addresses_are_checked_and_written_one_way() {
        for typed in ["02:12:34:56:78:9A", "02-12-34-56-78-9a", " 0212 3456 789a "] {
            assert_eq!(warning(typed), "");
            assert_eq!(parse(typed).unwrap(), "02:12:34:56:78:9a");
        }
        for (typed, why) in [
            ("", "12 digits"),
            ("02:12:34:56:78", "12 digits"),
            ("02:12:34:56:78:9g", "12 digits"),
            ("\u{e9}2:12:34:56:78:9", "12 digits"),
            ("00:00:00:00:00:00", "not usable"),
            ("ff:ff:ff:ff:ff:ff", "even"),
            ("01:12:34:56:78:9a", "even"),
        ] {
            assert!(warning(typed).contains(why), "{typed}: {}", warning(typed));
        }
    }

    #[test]
    fn a_saved_choice_opens_as_it_was_and_closes_unchanged() {
        let typed = r"02\:12\:34\:56\:78\:9A";
        for (wired, saved, key, value) in [
            (false, "", "802-11-wireless.cloned-mac-address", ""),
            (false, "stable-ssid", "802-11-wireless.cloned-mac-address", "stable-ssid"),
            (false, typed, "802-11-wireless.cloned-mac-address", "02:12:34:56:78:9a"),
            (true, "stable", "802-3-ethernet.cloned-mac-address", "stable"),
        ] {
            let mut e = editor(wired, saved);
            assert_eq!(e.setting().unwrap(), [key, value]);
            assert!(matches!(e.key(Key::Run), Action::Cancel), "{saved}");
        }
    }

    #[test]
    fn random_and_a_value_from_nmcli_can_be_applied_again() {
        for saved in ["random", "permanent"] {
            let mut e = editor(false, saved);
            assert!(matches!(e.key(Key::Run), Action::Stay));
            assert!(e.trial.busy(), "{saved}");
        }
    }

    #[test]
    fn custom_needs_an_address_and_only_then_has_a_second_row() {
        let mut e = editor(false, "");
        e.key(Key::Down);
        assert_eq!(e.selected(), 0);
        e.key(Key::Left);
        assert_eq!(e.mode, Mode::Custom);
        assert!(matches!(e.key(Key::Run), Action::Message(_)));
        assert!(!e.trial.busy());
        e.key(Key::Down);
        assert!(matches!(e.key(Key::Ok), Action::Type(Input::Mac, _)));
        e.set(Input::Mac, "0212".into());
        assert!(e.setting().is_err());
        e.set(Input::Mac, "0212 3456 789A".into());
        assert_eq!(e.setting().unwrap()[1], "02:12:34:56:78:9a");
    }

    #[test]
    fn the_card_names_the_choice_and_the_address_in_use() {
        let shown = |port: &str, saved: &str| {
            let live = "02:00:00:00:00:01".into();
            let details = Details {
                port: port.into(),
                mac: saved.into(),
                live_mac: live,
                ..Details::default()
            };
            lines(&details).into_iter().map(|line| line.value).collect::<Vec<_>>()
        };
        assert_eq!(shown("", ""), ["Default", "02:00:00:00:00:01"]);
        assert_eq!(shown("", "stable-ssid"), ["Per Network", "02:00:00:00:00:01"]);
        assert_eq!(shown("lan0", "stable"), ["Per Port"]);
        assert_eq!(shown("lan0", "02:12:34:56:78:9a"), ["02:12:34:56:78:9a"]);
        assert_eq!(shown("lan0", "permanent"), ["permanent"]);
    }

    #[test]
    fn every_explanation_fits_and_stealth_adds_one_only_where_it_matters() {
        let width = super::super::detail_layout(0).row_w(false) - 2 * metric::WIFI_TEXT_PAD_L;
        for (wired, mode) in [false, true].into_iter().flat_map(|w| MODES.map(|m| (w, m))) {
            let e = Editor { mode, stealth: true, ..editor(wired, "") };
            let notes: Vec<_> = e.view().rows.into_iter().filter(|r| r.kind == 6).collect();
            let recognizable = matches!(mode, Mode::Stable | Mode::Custom);
            assert_eq!(notes.len(), if recognizable { 2 } else { 1 }, "{mode:?}");
            for note in notes {
                assert!(super::super::tw(&note.value) <= width, "{}", note.value);
            }
        }
    }
}
