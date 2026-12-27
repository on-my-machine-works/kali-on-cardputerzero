use super::{action, card_kv, fit, ip, mac, metric, trial::Trial, tw};
use super::{DetailAct, DetailRow, DetailView, Details};
use crate::FlipperKey as Key;

pub trait Form {
    fn title(&self) -> &'static str;
    fn view(&self) -> DetailView;
    fn selected(&self) -> i32;
    fn set(&mut self, input: Input, value: String);
    fn key(&mut self, key: Key) -> Action;
    fn trial(&self) -> &Trial;
    fn trial_mut(&mut self) -> &mut Trial;
}

pub fn open(
    details: &Details,
    card: DetailAct,
    was_active: bool,
) -> Result<Box<dyn Form>, &'static str> {
    match card {
        DetailAct::Card(version) => Ok(Box::new(ip::Editor::open(details, version, was_active)?)),
        _ => Ok(Box::new(mac::Editor::open(details, was_active))),
    }
}

pub enum Action {
    Stay,
    Cancel,
    Type(Input, String),
    Message(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Ip(ip::Field, ip::Version),
    Mac,
}

impl Input {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ip(field, v) => field.label(v),
            Self::Mac => "MAC Address",
        }
    }

    pub fn example(self) -> &'static str {
        match self {
            Self::Ip(field, v) => field.example(v),
            Self::Mac => "02:12:34:56:78:9a",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Ip(field, v) => field.hint(v),
            Self::Mac => "12 digits, colons are optional.",
        }
    }

    pub fn warning(self, text: &str) -> &'static str {
        match self {
            Self::Ip(field, v) => field.warning(v, text),
            Self::Mac => mac::warning(text),
        }
    }
}

pub(super) fn choice(label: &str, value: &str) -> DetailRow {
    let mut row = action(label, DetailAct::None);
    row.toggle = true;
    row.value = value.into();
    row
}

pub(super) fn input(label: &str, value: &str, empty: &str) -> DetailRow {
    let label = format!("{label}:");
    let width = super::detail_layout(0).row_w(true)
        - metric::WIFI_TEXT_PAD_L
        - tw(&label)
        - metric::WIFI_LABEL_GAP
        - metric::WIFI_ROW_PAD_R
        - metric::CARD_CHEVRON_W;
    let mut row = card_kv(&label, &fit(if value.is_empty() { empty } else { value }, width));
    row.in_card = false;
    row.selectable = true;
    row.h = metric::WIFI_ROW_H;
    row
}

pub(super) fn place(mut rows: Vec<DetailRow>) -> DetailView {
    let gap = metric::WIFI_ROW_PITCH - metric::WIFI_ROW_H;
    let mut y = 0;
    for row in &mut rows {
        row.y = y;
        y += row.h + if row.selectable { gap } else { 0 };
    }
    let content_h = rows.last().map_or(0, |row| row.y + row.h);
    DetailView { rows, content_h }
}

pub(super) fn step(key: Key, from: usize, count: usize) -> usize {
    let last = count as i32 - 1;
    match key {
        Key::Up => (from + count - 1) % count,
        Key::Down => (from + 1) % count,
        _ => key.jump(from as i32, last, last).map_or(from, |to| to as usize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_card_opens_its_own_form() {
        let details = super::super::parse_details("Home", "ipv4.method:auto\nipv6.method:auto");
        for (card, title) in [
            (DetailAct::Card(ip::Version::V4), "IPv4 Settings"),
            (DetailAct::Card(ip::Version::V6), "IPv6 Settings"),
            (DetailAct::Mac, "MAC Address"),
        ] {
            assert_eq!(open(&details, card, false).ok().unwrap().title(), title);
        }
    }
}
