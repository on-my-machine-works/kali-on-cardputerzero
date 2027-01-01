//! Target picker view-model: cz-targets.json MRU + local presets + a typed
//! value from the input bar. Used by `[8] Query` in cz-lookglass and the scan
//! profile view in cz-netmap, so both pickers show the same list in the same way.

use cz_hub::{HubFile, Kind, Target};

use crate::geometry::fit_px;
use crate::keys::DeckKey;
use crate::model::{Row, Tone};
use crate::nav::ListNav;

/// DeckChrome is generated independently in each app's Slint module.
#[macro_export]
macro_rules! attach_recent {
    ($ui:expr, $chrome:ident) => {{
        $crate::attach_recent!($ui, $chrome, || true)
    }};
    ($ui:expr, $chrome:ident, $allow:expr) => {{
        let weak = $ui.as_weak();
        let allow = $allow;
        let recent = std::cell::RefCell::new($crate::cz_hub::recent::Recent::default());
        $ui.global::<$chrome>().on_recent_key(move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let chrome = ui.global::<$chrome>();
            if text.is_empty() && !allow() {
                return;
            }
            let mut recent = recent.borrow_mut();
            if text.is_empty() {
                *recent = $crate::cz_hub::recent::Recent::open();
            } else {
                use $crate::keys::{map, DeckKey, KeyCtx};
                match map(&text, false, KeyCtx::default()) {
                    Some(DeckKey::Up) => recent.move_by(-1),
                    Some(DeckKey::Down) => recent.move_by(1),
                    Some(DeckKey::PageUp) => {
                        recent.move_by(-($crate::cz_hub::recent::PAGE as isize))
                    }
                    Some(DeckKey::PageDown) => {
                        recent.move_by($crate::cz_hub::recent::PAGE as isize)
                    }
                    Some(DeckKey::Home) => recent.move_by(isize::MIN),
                    Some(DeckKey::End) => recent.move_by(isize::MAX),
                    Some(DeckKey::Left) => recent.cycle(-1),
                    Some(DeckKey::Right) => recent.cycle(1),
                    Some(DeckKey::Esc | DeckKey::Back | DeckKey::Soft(0)) => {
                        chrome.set_recent_filter("".into());
                        return;
                    }
                    Some(DeckKey::Enter) => {
                        chrome.set_recent_filter("".into());
                        if let Some(value) = recent.value() {
                            chrome.set_input_text(value.into());
                            chrome.invoke_input_edited(value.into());
                        }
                        return;
                    }
                    _ => return,
                }
            }
            let rows: Vec<slint::SharedString> = recent
                .rows()
                .map(|t| format!("{}    {}", t.kind.wire_name(), t.value).into())
                .collect();
            chrome.set_recent_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
            chrome.set_recent_index(recent.index() as i32);
            chrome.set_recent_filter(recent.filter().into());
        });
    }};
}

/// What Enter in the input bar chose.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Listed(Target),
    /// The text itself, a target that the list may not have.
    Typed(Target),
}

pub struct TargetPicker {
    /// Accepted kinds (empty = all).
    pub kinds: Vec<Kind>,
    /// Fallback local presets (e.g. local interface CIDRs, 10.55.0.0/24).
    pub presets: Vec<Target>,
    /// Hub MRU, filtered by `kinds`, shown first so cross-app Tab handoffs
    /// focus the freshly shared target immediately.
    pub recent: Vec<Target>,
    /// Case-insensitive substring filter from the input bar.
    pub filter: String,
    pub nav: ListNav,
    shown: Vec<Target>,
    last_top_recent: Option<(Kind, String)>,
    /// The user moved to the selected row after the last change of the filter.
    moved: bool,
}

impl TargetPicker {
    /// `(title, x, w, right)` for `cz_kit::slint_cols!`.
    pub const COLUMNS: &'static [(&'static str, u32, u32, bool)] =
        &[("Target", 6, 170, false), ("Kind", 182, 34, false), ("Source", 222, 88, false)]; // not-a-panel-dimension

    pub fn new(kinds: &[Kind]) -> Self {
        Self {
            kinds: kinds.to_vec(),
            presets: Vec::new(),
            recent: Vec::new(),
            filter: String::new(),
            nav: ListNav::table(),
            shown: Vec::new(),
            last_top_recent: None,
            moved: false,
        }
    }

    fn accepts(&self, t: &Target) -> bool {
        self.kinds.is_empty() || self.kinds.contains(&t.kind)
    }

    /// Replace the MRU part from a fresh hub read. When another app pushes a
    /// new top MRU target, a selection that is still at the top (and has no
    /// filter) goes to it, so `Tab -> Enter` acts on it immediately. A user who
    /// has moved down keeps the target under the cursor.
    pub fn refresh(&mut self, file: &HubFile) {
        self.recent = file.recent_targets.iter().filter(|t| self.accepts(t)).cloned().collect();
        let new_top = self.recent.first().map(Target::key);
        let top_changed = new_top.is_some() && new_top != self.last_top_recent;
        self.last_top_recent = new_top;
        self.rebuild_with(top_changed && self.filter.is_empty() && self.nav.sel == 0);
    }

    pub fn set_presets(&mut self, presets: Vec<Target>) {
        let next: Vec<Target> = presets.into_iter().filter(|t| self.accepts(t)).collect();
        if next != self.presets {
            self.presets = next;
            self.rebuild_with(false);
        }
    }

    /// Show the targets that have `f` in them. The cursor stays on its target, or goes to
    /// the first one.
    pub fn set_filter(&mut self, f: &str) {
        let before = self.selected().map(Target::key);
        self.filter = f.trim().to_ascii_lowercase();
        self.moved = false;
        self.rebuild_with(false);
        if self.selected().map(Target::key) != before {
            self.nav.home();
        }
    }

    pub fn key(&mut self, key: DeckKey) -> bool {
        let moves = self.nav.key(key);
        self.moved |= moves;
        moves
    }

    /// The target that Enter chooses after `text` was typed as the filter. A row that the
    /// user moved to comes first, then a complete address or dotted name, then the selected
    /// match: `intra` is a valid name too, but the list shows what it stands for.
    pub fn accept(&self, text: &str, source: &str) -> Option<Entry> {
        let typed = self.typed(text, source);
        let complete = typed.as_ref().is_some_and(|t| {
            t.kind != Kind::Fqdn || t.value.contains('.') || self.shown.iter().any(|s| s.key() == t.key())
        });
        if self.moved || (!complete && !self.filter.is_empty()) {
            if let Some(row) = self.selected() {
                return Some(Entry::Listed(row.clone()));
            }
        }
        typed.map(Entry::Typed)
    }

    fn rebuild_with(&mut self, select_top: bool) {
        let keep = (!select_top).then(|| self.selected().map(Target::key)).flatten();
        let mut shown: Vec<Target> = Vec::new();
        for t in self.recent.iter().chain(self.presets.iter()) {
            if shown.iter().any(|s| s.key() == t.key()) {
                continue;
            }
            if !self.filter.is_empty()
                && !t.value.to_ascii_lowercase().contains(&self.filter)
                && !t.label.to_ascii_lowercase().contains(&self.filter)
            {
                continue;
            }
            shown.push(t.clone());
        }
        self.shown = shown;
        self.nav.set_len(self.shown.len());
        if select_top {
            self.nav.home();
        } else if let Some(k) = keep {
            if let Some(i) = self.shown.iter().position(|t| t.key() == k) {
                self.nav.select(i);
            }
        }
    }

    /// Everything currently listed (hub MRU first, then local fallback presets).
    pub fn shown(&self) -> &[Target] {
        &self.shown
    }

    pub fn selected(&self) -> Option<&Target> {
        self.nav.selected(&self.shown)
    }

    /// A target from typed text (Ctrl+K input), if it parses and is accepted.
    pub fn typed(&self, text: &str, source: &str) -> Option<Target> {
        Target::parse(text, source, "typed").filter(|t| self.accepts(t))
    }

    /// Rows for the visible window.
    pub fn visible_rows(&self) -> Vec<Row> {
        self.nav
            .visible()
            .filter_map(|i| self.shown.get(i))
            .map(|t| {
                let preset = !self.recent.iter().any(|r| r.key() == t.key())
                    && self.presets.iter().any(|p| p.key() == t.key());
                let row = Row::new([
                    fit_px(&t.value, 170), // not-a-panel-dimension
                    fit_px(t.kind.as_str(), 34),
                    fit_px(if t.source.is_empty() { "-" } else { &t.source }, 88),
                ]);
                let row = if t.label.is_empty() { row } else { row.sub(fit_px(&t.label, 302)) };
                if preset {
                    row.tone(Tone::Accent)
                } else {
                    row
                }
            })
            .collect()
    }
}

/// Presets for the local interfaces: each IPv4 network as a CIDR target,
/// plus the USB gadget subnet the image always uses.
pub fn local_cidr_presets(source: &str) -> Vec<Target> {
    let mut v: Vec<Target> = crate::system::ipv4_addrs()
        .into_iter()
        .filter(|a| a.prefix < 32)
        .map(|a| Target::new(Kind::Cidr, a.cidr(), source, format!("{} network", a.name)))
        .collect();
    if !v.iter().any(|t| t.value == "10.55.0.0/24") {
        v.push(Target::new(Kind::Cidr, "10.55.0.0/24", source, "usb0 gadget"));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> HubFile {
        let mut f = HubFile::default();
        f.push_front([
            Target::new(Kind::Cidr, "10.0.20.0/24", "cz-jack", "VLAN 20 Corp"),
            Target::new(Kind::Ip, "10.0.20.1", "cz-jack", "Default GW"),
            Target::new(Kind::Fqdn, "intranet.lan", "cz-pktlens", "mDNS/DNS"),
        ]);
        f
    }

    #[test]
    fn filters_kinds_and_text() {
        let mut p = TargetPicker::new(&[Kind::Ip, Kind::Fqdn]);
        p.refresh(&file());
        assert_eq!(p.shown().len(), 2);
        p.set_filter("intra");
        assert_eq!(p.shown().len(), 1);
        assert_eq!(p.selected().unwrap().value, "intranet.lan");
        assert!(p.typed("10.0.20.0/24", "x").is_none());
        assert_eq!(p.typed("api.example.com", "x").unwrap().kind, Kind::Fqdn);
    }

    #[test]
    fn enter_takes_the_match_or_a_complete_new_target() {
        let mut p = TargetPicker::new(&[Kind::Ip, Kind::Fqdn]);
        let mut f = file();
        f.push_front([Target::new(Kind::Ip, "10.0.20.15", "cz-netmap", "")]);
        p.refresh(&f);
        let listed = |p: &TargetPicker, text: &str| match p.accept(text, "x") {
            Some(Entry::Listed(t)) => t.value,
            other => panic!("{text}: {other:?}"),
        };
        let typed = |p: &TargetPicker, text: &str| match p.accept(text, "x") {
            Some(Entry::Typed(t)) => t.value,
            other => panic!("{text}: {other:?}"),
        };
        for (part, whole) in [("intra", "intranet.lan"), ("INTRA", "intranet.lan"), ("10.0", "10.0.20.15"), ("gw", "10.0.20.1")] {
            p.set_filter(part);
            assert_eq!(listed(&p, part), whole);
        }
        // Complete, although a listed target has it as its start.
        p.set_filter("10.0.20.1");
        assert_eq!(p.shown().len(), 2);
        assert_eq!(typed(&p, "10.0.20.1"), "10.0.20.1");
        p.set_filter("intranet.la");
        assert_eq!(typed(&p, "intranet.la"), "intranet.la");
        // Nothing matches: a short name is a name, and a part of an address is nothing.
        p.set_filter("printer");
        assert_eq!(typed(&p, "printer"), "printer");
        p.set_filter("172.16");
        assert_eq!(p.accept("172.16", "x"), None);

        // A row that the user moved to is meant, whatever the text is.
        p.set_filter("10.0.20.1");
        assert!(p.key(DeckKey::Down) && !p.key(DeckKey::Enter));
        assert_eq!(listed(&p, "10.0.20.1"), "10.0.20.1");
        p.key(DeckKey::Up);
        assert_eq!(listed(&p, "10.0.20.1"), "10.0.20.15");
        p.set_filter("10.0.20.12");
        assert_eq!(typed(&p, "10.0.20.12"), "10.0.20.12", "typing goes on after a move");

        // An empty field chooses nothing, and neither does a target that was never a filter.
        p.set_filter("");
        assert_eq!(p.accept("", "x"), None);
        assert_eq!(typed(&p, "router"), "router");
    }

    #[test]
    fn a_new_filter_starts_at_its_first_match() {
        let mut p = TargetPicker::new(&[]);
        p.refresh(&file());
        p.key(DeckKey::End);
        assert_eq!(p.selected().unwrap().value, "intranet.lan");
        p.set_filter("in");
        assert_eq!(p.selected().unwrap().value, "intranet.lan", "it matches, so it stays");
        p.set_filter("10.0");
        assert_eq!(p.nav.sel, 0);
        assert_eq!(p.selected().unwrap().value, "10.0.20.0/24");
    }

    #[test]
    fn mru_first_focuses_new_push_and_preserves_same_top() {
        let mut p = TargetPicker::new(&[Kind::Cidr]);
        p.set_presets(vec![Target::new(Kind::Cidr, "10.55.0.0/24", "x", "usb0")]);
        assert_eq!(p.selected().unwrap().value, "10.55.0.0/24");

        // Fresh hub push puts MRU at row 0 and selects it immediately.
        let f = file();
        p.refresh(&f);
        assert_eq!(p.shown()[0].value, "10.0.20.0/24");
        assert_eq!(p.selected().unwrap().value, "10.0.20.0/24");
        assert_eq!(p.shown()[1].value, "10.55.0.0/24");

        // User moves down to preset; re-reading same top MRU keeps selection.
        p.nav.down();
        assert_eq!(p.selected().unwrap().value, "10.55.0.0/24");
        p.refresh(&f);
        assert_eq!(p.selected().unwrap().value, "10.55.0.0/24");

        // A new top target moves the rows, and the cursor stays with its own.
        let mut f2 = f;
        f2.push_front([Target::new(Kind::Cidr, "192.168.1.0/24", "cz-netmap", "")]);
        p.refresh(&f2);
        assert_eq!(p.shown()[0].value, "192.168.1.0/24");
        assert_eq!(p.selected().unwrap().value, "10.55.0.0/24");
        assert_eq!(p.nav.sel, 2);

        // At the top, the next one is selected at once.
        p.nav.home();
        let mut f3 = f2.clone();
        f3.push_front([Target::new(Kind::Cidr, "172.16.0.0/16", "cz-jack", "")]);
        p.refresh(&f3);
        assert_eq!(p.selected().unwrap().value, "172.16.0.0/16");
        p.refresh(&f2);
        assert_eq!(p.selected().unwrap().value, "192.168.1.0/24");
        let rows = p.visible_rows();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].tone, Tone::Fg);
        assert_eq!(rows[2].tone, Tone::Accent);
        assert!(rows.iter().all(|r| crate::geometry::row_px(&r.cells[0]) <= 170)); // not-a-panel-dimension
    }
}
