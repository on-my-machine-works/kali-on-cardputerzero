//! Plain-Rust view models, converted to each app's generated Slint structs by
//! the macros below (each app compiles its own copy of cz-kit's components,
//! so cz-kit cannot name the generated types itself).

/// Index into `DeckTheme.tone()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum Tone {
    #[default]
    Fg = 0,
    Dim = 1,
    Accent = 2,
    Accent2 = 3,
    Ok = 4,
    Warn = 5,
    Bad = 6,
    Disabled = 7,
}

/// One 24px table row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub cells: Vec<String>,
    pub sub: String,
    pub tone: Tone,
    pub badge: String,
    pub badge_tone: Tone,
    /// Inline bar fractions (0..1), e.g. MTR avg / worst.
    pub bar: f32,
    pub bar2: f32,
}

impl Row {
    pub fn new<I, S>(cells: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self { cells: cells.into_iter().map(Into::into).collect(), ..Default::default() }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn sub(mut self, sub: impl Into<String>) -> Self {
        self.sub = sub.into();
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn badge(mut self, badge: impl Into<String>, tone: Tone) -> Self {
        self.badge = badge.into();
        self.badge_tone = tone;
        self
    }

    pub fn bars(mut self, bar: f32, bar2: f32) -> Self {
        self.bar = bar;
        self.bar2 = bar2;
        self
    }
}

/// One 12px key/value line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kv {
    pub key: String,
    pub value: String,
    pub tone: Tone,
}

impl Kv {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self { key: key.into(), value: value.into(), tone: Tone::Fg }
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
}

/// One soft tab (keys 4..8). Slot 0 is always [`Softkey::close`]; an empty
/// label leaves the slot clear.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Softkey {
    pub label: String,
    pub enabled: bool,
    /// Rendered as `[LOCKED]`: an active probe while Passive is on.
    pub locked: bool,
    /// Rendered inverted: a toggle that is currently on.
    pub active: bool,
}

impl Softkey {
    pub fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), enabled: true, locked: false, active: false }
    }

    pub fn disabled(label: impl Into<String>) -> Self {
        Self { enabled: false, ..Self::new(label) }
    }

    /// An empty slot: nothing is drawn there, as the shell leaves a slot clear.
    pub fn none() -> Self {
        Self::disabled("")
    }

    /// Slot 0 by the panel's convention: `Close` at an app's top level,
    /// `Back` inside a sub-view. Apps treat `Soft(0)` exactly like Esc.
    pub fn close(back: bool) -> Self {
        Self::new(if back { "Back" } else { "Close" })
    }

    /// A key that transmits or probes: locked while Passive is on.
    pub fn probe(label: impl Into<String>, passive: bool) -> Self {
        Self { locked: passive, ..Self::new(label) }
    }

    pub fn active(mut self, on: bool) -> Self {
        self.active = on;
        self
    }

    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }

    /// Whether pressing the key should do anything.
    pub fn usable(&self) -> bool {
        self.enabled && !self.locked
    }
}

/// One status-strip chip, e.g. `[OBSERVE]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chip {
    pub text: String,
    pub tone: Tone,
}

impl Chip {
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self { text: text.into(), tone }
    }
}

/// `[eth0 10.0.1.42]`-style strip label, at most 17 chars (the strip slot):
/// a long interface name is dropped before the address is cut.
pub fn iface_label(iface: &str, ip: Option<&str>) -> String {
    let full = match ip {
        Some(ip) if !ip.is_empty() => format!("[{iface} {ip}]"),
        _ => format!("[{iface} --]"),
    };
    if full.chars().count() <= 17 {
        return full;
    }
    match ip {
        Some(ip) if !ip.is_empty() && ip.len() <= 15 => format!("[{ip}]"),
        _ => crate::geometry::fit(&full, 17),
    }
}

/// Build a `ModelRc<$Row>` from `&[cz_kit::Row]`.
#[macro_export]
macro_rules! slint_rows {
    ($Row:ident, $rows:expr) => {{
        let rows: &[$crate::Row] = $rows;
        let v: ::std::vec::Vec<$Row> = rows
            .iter()
            .map(|r| $Row {
                cells: $crate::slint::ModelRc::new($crate::slint::VecModel::from(
                    r.cells
                        .iter()
                        .map(|c| $crate::slint::SharedString::from(c.as_str()))
                        .collect::<::std::vec::Vec<_>>(),
                )),
                sub: r.sub.as_str().into(),
                tone: r.tone as i32,
                badge: r.badge.as_str().into(),
                badge_tone: r.badge_tone as i32,
                bar: r.bar,
                bar2: r.bar2,
            })
            .collect();
        $crate::slint::ModelRc::new($crate::slint::VecModel::from(v))
    }};
}

/// Build a `ModelRc<$Kv>` from `&[cz_kit::Kv]`.
#[macro_export]
macro_rules! slint_kvs {
    ($Kv:ident, $items:expr) => {{
        let items: &[$crate::Kv] = $items;
        let v: ::std::vec::Vec<$Kv> = items
            .iter()
            .map(|k| $Kv { key: k.key.as_str().into(), value: k.value.as_str().into(), tone: k.tone as i32 })
            .collect();
        $crate::slint::ModelRc::new($crate::slint::VecModel::from(v))
    }};
}

/// Build a `ModelRc<$Softkey>` (always 5 slots) from `&[cz_kit::Softkey]`.
#[macro_export]
macro_rules! slint_softkeys {
    ($Softkey:ident, $keys:expr) => {{
        let keys: &[$crate::Softkey] = $keys;
        let mut v: ::std::vec::Vec<$Softkey> = keys
            .iter()
            .take(5)
            .map(|k| $Softkey { label: k.label.as_str().into(), enabled: k.enabled, locked: k.locked, active: k.active })
            .collect();
        while v.len() < 5 {
            v.push($Softkey { label: "".into(), enabled: false, locked: false, active: false });
        }
        $crate::slint::ModelRc::new($crate::slint::VecModel::from(v))
    }};
}

/// Build a `ModelRc<$Chip>` from `&[cz_kit::Chip]`.
#[macro_export]
macro_rules! slint_chips {
    ($Chip:ident, $chips:expr) => {{
        let chips: &[$crate::Chip] = $chips;
        let v: ::std::vec::Vec<$Chip> =
            chips.iter().map(|c| $Chip { text: c.text.as_str().into(), tone: c.tone as i32 }).collect();
        $crate::slint::ModelRc::new($crate::slint::VecModel::from(v))
    }};
}

/// Build a `ModelRc<$DeckPopupLine>` from `&[cz_kit::screen::PopupLine]`.
#[macro_export]
macro_rules! slint_popup_lines {
    ($Line:ident, $lines:expr) => {{
        let lines: &[$crate::screen::PopupLine] = $lines;
        let v: ::std::vec::Vec<$Line> = lines
            .iter()
            .map(|l| $Line { text: l.text.as_str().into(), cells: $crate::model::strings(&l.cells) })
            .collect();
        $crate::slint::ModelRc::new($crate::slint::VecModel::from(v))
    }};
}

/// Build a `ModelRc<$DeckCol>` from `&[(title, x_px, w_px, right)]`.
#[macro_export]
macro_rules! slint_cols {
    ($Col:ident, $cols:expr) => {{
        let cols: &[(&str, u32, u32, bool)] = $cols;
        let v: ::std::vec::Vec<$Col> = cols
            .iter()
            .map(|(t, x, w, r)| $Col { title: (*t).into(), x: *x as f32, w: *w as f32, right: *r })
            .collect();
        $crate::slint::ModelRc::new($crate::slint::VecModel::from(v))
    }};
}

/// `ModelRc<f32>` from a slice (sparklines).
pub fn floats(values: &[f32]) -> slint::ModelRc<f32> {
    slint::ModelRc::new(slint::VecModel::from(values.to_vec()))
}

/// `ModelRc<SharedString>` from a slice (tab labels).
pub fn strings<S: AsRef<str>>(values: &[S]) -> slint::ModelRc<slint::SharedString> {
    slint::ModelRc::new(slint::VecModel::from(
        values.iter().map(|s| slint::SharedString::from(s.as_ref())).collect::<Vec<_>>(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_keys_lock_in_passive() {
        assert!(Softkey::probe("Lease", false).usable());
        let locked = Softkey::probe("Lease", true);
        assert!(locked.locked && !locked.usable());
        assert!(!Softkey::disabled("x").usable());
    }

    #[test]
    fn strip_label() {
        assert_eq!(iface_label("eth0", Some("10.0.1.42")), "[eth0 10.0.1.42]");
        assert_eq!(iface_label("usb0", None), "[usb0 --]");
        assert_eq!(iface_label("enp0s1", Some("192.168.252.4")), "[192.168.252.4]");
        assert!(iface_label("wlx00c0ca123456", None).chars().count() <= 17);
    }
}
