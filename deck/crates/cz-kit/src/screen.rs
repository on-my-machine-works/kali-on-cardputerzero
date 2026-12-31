//! A whole screen as plain data: chrome (title, chips, softkeys, spinner)
//! plus one body (a table or a key/value detail).
//!
//! An app's state machine renders itself to a [`Screen`] with no Slint in
//! sight, so its tests can assert on what the user would see. The app's glue
//! then pushes it to the window with [`apply_screen!`](crate::apply_screen),
//! which fills `DeckChrome` and the `DeckView` global behind `DeckBody`.

use crate::geometry::wrap_px;
use crate::keys::DeckKey;
use crate::model::{Chip, Kv, Row, Softkey, Tone};
use crate::nav::ListNav;

pub const TOAST_PX: u32 = 148;
/// The lines of an [`InspectPopup`] that the panel shows, and their width.
pub const POPUP_LINES: usize = 8;
pub const POPUP_PX: u32 = 282;

/// `(title, x, w, right_aligned)`, pixels.
pub type Col = (&'static str, u32, u32, bool);

/// A 13px header + either 5 x 22px single-line rows (`compact = true`) or
/// 4 x 28px two-line rows (`compact = false`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pub columns: Vec<Col>,
    /// The visible window only.
    pub rows: Vec<Row>,
    /// Single-line 5-row layout (auto-enabled when `nav.rows >= COMPACT_ROWS`).
    pub compact: bool,
    pub selected: i32,
    pub total: usize,
    pub top: usize,
    /// Replaces the column titles when not empty.
    pub header: String,
    /// `None` is the usual dim one.
    pub header_tone: Option<Tone>,
    pub empty: String,
    /// `(x, w)` of the badge slot, `(0, 0)` for none.
    pub badge: (u32, u32),
    /// `(x, w)` of the inline bar slot, `(0, 0)` for none.
    pub bar: (u32, u32),
}

impl Table {
    /// A table over `nav`'s list, building only the visible rows.
    /// Automatically uses 5-row compact pitch when `nav.rows >= COMPACT_ROWS`.
    pub fn windowed(columns: &[Col], nav: &ListNav, mut row: impl FnMut(usize) -> Row) -> Self {
        Self {
            columns: columns.to_vec(),
            rows: nav.visible().map(&mut row).collect(),
            compact: nav.rows >= crate::geometry::COMPACT_ROWS,
            selected: nav.sel_in_window(),
            total: nav.len,
            top: nav.top,
            ..Default::default()
        }
    }

    pub fn compact(mut self, yes: bool) -> Self {
        self.compact = yes;
        self
    }

    pub fn header(mut self, h: impl Into<String>) -> Self {
        self.header = h.into();
        self
    }

    pub fn header_tone(mut self, t: Tone) -> Self {
        self.header_tone = Some(t);
        self
    }

    pub fn empty(mut self, e: impl Into<String>) -> Self {
        self.empty = e.into();
        self
    }

    pub fn badge(mut self, x: u32, w: u32) -> Self {
        self.badge = (x, w);
        self
    }

    pub fn bar(mut self, x: u32, w: u32) -> Self {
        self.bar = (x, w);
        self
    }
}

/// A 13px heading + 9 x 12px key/value lines body.
#[derive(Clone, Debug, PartialEq)]
pub struct Detail {
    pub heading: String,
    /// `None` is the usual dim one.
    pub heading_tone: Option<Tone>,
    /// The visible window only.
    pub items: Vec<Kv>,
    pub selected: i32,
    pub total: usize,
    pub top: usize,
    pub key_w: u32,
    pub empty: String,
}

impl Detail {
    /// A detail page over `nav`'s list of `items`.
    pub fn windowed(heading: impl Into<String>, nav: &ListNav, items: &[Kv]) -> Self {
        Self {
            heading: heading.into(),
            heading_tone: None,
            items: nav.window(items).to_vec(),
            selected: nav.sel_in_window(),
            total: nav.len,
            top: nav.top,
            key_w: 84,
            empty: String::new(),
        }
    }

    pub fn empty(mut self, e: impl Into<String>) -> Self {
        self.empty = e.into();
        self
    }

    pub fn heading_tone(mut self, t: Tone) -> Self {
        self.heading_tone = Some(t);
        self
    }

    pub fn key_w(mut self, w: u32) -> Self {
        self.key_w = w;
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct QrView {
    pub heading: String,
    pub items: Vec<Kv>,
    pub payload: Vec<u8>,
    pub file_name: String,
    pub frame_idx: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Table(Table),
    Detail(Detail),
    Qr(QrView),
}

impl Default for Body {
    fn default() -> Self {
        Body::Table(Table::default())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PopupLine {
    pub text: String,
    /// The parts of a hex row, for a column each: the offset, eight bytes, eight characters.
    pub cells: Vec<String>,
}

impl PopupLine {
    fn hex(offset: usize, bytes: &[Option<u8>]) -> Self {
        let mut cells = vec![format!("{offset:03X}:")];
        cells.extend((0..8).map(|i| match bytes.get(i) {
            Some(Some(b)) => format!("{b:02X}"),
            Some(None) => "??".into(),
            None => String::new(),
        }));
        cells.extend(bytes.iter().map(|b| match b {
            Some(b @ 0x20..=0x7E) => char::from(*b).to_string(),
            Some(_) => ".".into(),
            None => "?".into(),
        }));
        let hex: Vec<_> = cells[1..9].iter().map(|c| format!("{c:2}")).collect();
        let text = format!("{} {}  |{}|", cells[0], hex.join(" "), cells[9..].concat());
        Self { text, cells }
    }
}

/// A window over the body with the whole of a text or of bytes that a row has to cut. While it
/// is open it takes every key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InspectPopup {
    pub title: String,
    pub lines: Vec<PopupLine>,
    pub top: usize,
}

impl InspectPopup {
    pub fn text(title: impl Into<String>, s: &str) -> Self {
        Self { title: title.into(), ..Self::default() }.and_text(s)
    }

    pub fn bytes(title: impl Into<String>, bytes: &[u8]) -> Self {
        Self::bytes_masked(title, bytes, &[])
    }

    /// `known_mask` is false for a byte that was not read. Past its end all bytes are known.
    pub fn bytes_masked(title: impl Into<String>, bytes: &[u8], known_mask: &[bool]) -> Self {
        Self { title: title.into(), ..Self::default() }.and_bytes(bytes, known_mask)
    }

    /// The whole of the selected row. Rows without a key go on with the row above them.
    pub fn row(nav: &ListNav, items: &[Kv]) -> Option<Self> {
        let first = items.get(..=nav.sel)?.iter().rposition(|kv| !kv.key.is_empty())?;
        let more = items[first + 1..].iter().take_while(|kv| kv.key.is_empty());
        let mut value = items[first].value.clone();
        for kv in more {
            value.push(' ');
            value.push_str(&kv.value);
        }
        Some(Self::text(items[first].key.as_str(), &value))
    }

    pub fn and_text(mut self, s: &str) -> Self {
        self.lines.extend(
            wrap_px(s, POPUP_PX).into_iter().map(|text| PopupLine { text, cells: Vec::new() }),
        );
        self
    }

    pub fn and_bytes(mut self, bytes: &[u8], known_mask: &[bool]) -> Self {
        let seen: Vec<Option<u8>> = bytes
            .iter()
            .enumerate()
            .map(|(i, b)| known_mask.get(i).is_none_or(|known| *known).then_some(*b))
            .collect();
        self.lines
            .extend(seen.chunks(8).enumerate().map(|(row, part)| PopupLine::hex(row * 8, part)));
        self
    }

    /// Puts `line` at the top, as far as the end allows it.
    pub fn scroll_to(&mut self, line: usize) {
        self.top = line.min(self.lines.len().saturating_sub(POPUP_LINES));
    }

    pub fn visible(&self) -> &[PopupLine] {
        &self.lines[self.top..(self.top + POPUP_LINES).min(self.lines.len())]
    }

    /// Which lines are on the panel, as in `9-16/40`.
    pub fn place(&self) -> String {
        let shown = self.visible().len();
        format!("{}-{}/{}", self.top + shown.min(1), self.top + shown, self.lines.len())
    }

    /// Gives `key` to the window in `open`. False when there is none, so that the view gets it.
    pub fn take_key(open: &mut Option<Self>, key: DeckKey) -> bool {
        const PAGE: usize = POPUP_LINES - 1;
        let Some(popup) = open else {
            return false;
        };
        let to = match key {
            DeckKey::Up => popup.top.saturating_sub(1),
            DeckKey::Down => popup.top + 1,
            DeckKey::Left | DeckKey::PageUp => popup.top.saturating_sub(PAGE),
            DeckKey::Right | DeckKey::PageDown => popup.top + PAGE,
            DeckKey::Home => 0,
            DeckKey::End => popup.lines.len(),
            DeckKey::Esc | DeckKey::Back | DeckKey::Enter | DeckKey::Soft(0) => {
                *open = None;
                return true;
            }
            _ => popup.top,
        };
        popup.scroll_to(to);
        true
    }
}

/// Everything the window shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screen {
    /// Breadcrumb view title, cut by the scaffold where the chips start.
    pub title: String,
    pub chips: Vec<Chip>,
    pub softkeys: Vec<Softkey>,
    pub busy: bool,
    /// Typed text starts the input bar here, as `KeyCtx::search_view` says to `keys::map`.
    pub search_view: bool,
    pub progress: String,
    /// Transient strip notice ("" = none).
    pub toast: String,
    pub body: Body,
    pub popup: Option<InspectPopup>,
    /// The panel stays lit while this is in front, because something runs that nobody presses a
    /// key for.
    pub keep_awake: bool,
}

impl Screen {
    pub fn keep_awake(mut self, on: bool) -> Self {
        self.keep_awake = on;
        self
    }

    /// Puts an open window over the view. Only `Back` does something then, so the other soft
    /// keys go, and letters move in the text also where they start a search.
    pub fn with_popup(mut self, popup: &Option<InspectPopup>) -> Self {
        if popup.is_some() {
            self.softkeys = vec![Softkey::close(true)];
            self.softkeys.resize_with(5, Softkey::none);
            self.search_view = false;
            self.popup.clone_from(popup);
        }
        self
    }

    pub fn table(&self) -> Option<&Table> {
        match &self.body {
            Body::Table(t) => Some(t),
            Body::Detail(_) | Body::Qr(_) => None,
        }
    }

    pub fn detail(&self) -> Option<&Detail> {
        match &self.body {
            Body::Detail(d) => Some(d),
            Body::Table(_) | Body::Qr(_) => None,
        }
    }

    pub fn qr(&self) -> Option<&QrView> {
        match &self.body {
            Body::Qr(q) => Some(q),
            Body::Table(_) | Body::Detail(_) => None,
        }
    }

    /// Every piece of text on the body and in the window over it, for tests
    /// (`screen.text().contains(..)`).
    pub fn text(&self) -> String {
        let mut s = String::new();
        match &self.body {
            Body::Table(t) => {
                s.push_str(&t.header);
                for r in &t.rows {
                    s.push('\n');
                    s.push_str(&r.cells.join(" | "));
                    if !r.sub.is_empty() {
                        s.push_str(" / ");
                        s.push_str(&r.sub);
                    }
                    if !r.badge.is_empty() {
                        s.push(' ');
                        s.push_str(&r.badge);
                    }
                }
                if t.rows.is_empty() {
                    s.push('\n');
                    s.push_str(&t.empty);
                }
            }
            Body::Detail(d) => {
                s.push_str(&d.heading);
                for kv in &d.items {
                    s.push('\n');
                    s.push_str(&kv.key);
                    s.push_str(": ");
                    s.push_str(&kv.value);
                }
                if d.items.is_empty() {
                    s.push('\n');
                    s.push_str(&d.empty);
                }
            }
            Body::Qr(q) => {
                s.push_str(&q.heading);
                for kv in &q.items {
                    s.push('\n');
                    s.push_str(&kv.key);
                    s.push_str(": ");
                    s.push_str(&kv.value);
                }
            }
        }
        if let Some(p) = &self.popup {
            s.push_str(&format!("\n[{} {}]", p.title, p.place()));
            for line in p.visible() {
                s.push('\n');
                s.push_str(&line.text);
            }
        }
        s
    }
}

/// Push a [`Screen`] to an app window. The app's `.slint` must import and
/// re-export `DeckChrome` and `DeckView` (and use `DeckBody`), and the Rust
/// module must have the generated `DeckChrome`, `DeckView`, `DeckRow`,
/// `DeckKv`, `DeckCol`, `DeckSoftkey`, `DeckChip`, `DeckPopupLine` types in
/// scope (`slint::include_modules!()` does that).
#[macro_export]
macro_rules! apply_screen {
    ($ui:expr, $screen:expr) => {{
        use $crate::slint::ComponentHandle as _;
        let s: &$crate::screen::Screen = $screen;
        $crate::system::set_keep_awake(s.keep_awake);
        let chrome = $ui.global::<DeckChrome>();
        // The scaffold knows where the chips start, so it cuts the title there.
        chrome.set_view_title(s.title.replace(char::is_control, " ").as_str().into());
        chrome.set_chips($crate::slint_chips!(DeckChip, &s.chips));
        chrome.set_softkeys($crate::slint_softkeys!(DeckSoftkey, &s.softkeys));
        chrome.set_busy(s.busy);
        chrome.set_search_view(s.search_view);
        chrome.set_letters_are_text($crate::keys::letters_are_text());
        chrome.set_progress(s.progress.as_str().into());
        chrome.set_toast($crate::geometry::fit_title_px(&s.toast, $crate::screen::TOAST_PX).as_str().into());
        chrome.set_popup_open(s.popup.is_some());
        if let Some(p) = &s.popup {
            chrome.set_popup_title(p.title.as_str().into());
            chrome.set_popup_place(p.place().as_str().into());
            chrome.set_popup_lines($crate::slint_popup_lines!(DeckPopupLine, p.visible()));
            chrome.set_popup_total(p.lines.len() as i32);
            chrome.set_popup_top(p.top as i32);
        }
        let v = $ui.global::<DeckView>();
        match &s.body {
            $crate::screen::Body::Table(t) => {
                v.set_page(0);
                v.set_columns($crate::slint_cols!(DeckCol, &t.columns));
                v.set_rows($crate::slint_rows!(DeckRow, &t.rows));
                v.set_compact(t.compact);
                v.set_header_text(t.header.as_str().into());
                v.set_header_tone(t.header_tone.unwrap_or($crate::Tone::Dim) as i32);
                v.set_badge_x(t.badge.0 as f32);
                v.set_badge_w(t.badge.1 as f32);
                v.set_bar_x(t.bar.0 as f32);
                v.set_bar_w(t.bar.1 as f32);
                v.set_selected(t.selected);
                v.set_total(t.total as i32);
                v.set_top(t.top as i32);
                v.set_empty_text(t.empty.as_str().into());
            }
            $crate::screen::Body::Detail(d) => {
                v.set_page(1);
                v.set_heading(d.heading.as_str().into());
                v.set_header_tone(d.heading_tone.unwrap_or($crate::Tone::Dim) as i32);
                v.set_items($crate::slint_kvs!(DeckKv, &d.items));
                v.set_key_w(d.key_w as f32);
                v.set_selected(d.selected);
                v.set_total(d.total as i32);
                v.set_top(d.top as i32);
                v.set_empty_text(d.empty.as_str().into());
            }
            $crate::screen::Body::Qr(q) => {
                v.set_page(2);
                v.set_heading(q.heading.as_str().into());
                v.set_items($crate::slint_kvs!(DeckKv, &q.items));
                v.set_qr_image($crate::qr::render_view_image(q));
            }
        }
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windowed_table_builds_only_visible_rows() {
        let mut nav = ListNav::table();
        nav.set_len(100);
        nav.select(42);
        let mut built = Vec::new();
        let t = Table::windowed(&[("N", 6, 60, false)], &nav, |i| {
            built.push(i);
            Row::new([i.to_string()])
        });
        assert!(!t.compact);
        assert_eq!(built, vec![39, 40, 41, 42]);
        assert_eq!(t.selected, 3);
        assert_eq!((t.total, t.top), (100, 39));

        let mut cnav = ListNav::compact_table();
        cnav.set_len(20);
        cnav.select(6);
        let ct = Table::windowed(&[("N", 6, 60, false)], &cnav, |i| Row::new([i.to_string()]));
        assert!(ct.compact);
        assert_eq!(ct.rows.len(), 5);
    }

    #[test]
    fn detail_window_and_text() {
        let items: Vec<Kv> = (0..15).map(|i| Kv::new(format!("k{i}"), format!("v{i}"))).collect();
        let mut nav = ListNav::detail();
        nav.set_len(items.len());
        nav.end();
        let d = Detail::windowed("H", &nav, &items);
        assert_eq!(d.items.len(), 9);
        assert_eq!(d.items[8].key, "k14");
        let s = Screen { body: Body::Detail(d), ..Default::default() };
        assert!(s.text().contains("k14: v14"));
        assert!(s.detail().is_some() && s.table().is_none());
    }

    #[test]
    fn a_popup_shows_the_whole_text_and_scrolls() {
        let long = "-----BEGIN KEY----- ".repeat(40);
        let popup = InspectPopup::text("Key", &format!("first\n\n{long}"));
        assert_eq!((popup.lines[0].text.as_str(), popup.lines[1].text.as_str()), ("first", ""));
        for line in &popup.lines {
            assert!(crate::geometry::row_px(&line.text) <= POPUP_PX, "{}", line.text);
        }
        let words: Vec<_> = popup.lines.iter().flat_map(|l| l.text.split_whitespace()).collect();
        assert_eq!(words[1..].join(" "), long.trim_end());

        let mut open = Some(popup);
        let n = open.as_ref().unwrap().lines.len();
        assert!(n > 2 * POPUP_LINES, "{n}");
        let top = |open: &Option<InspectPopup>| open.as_ref().unwrap().top;
        for (key, want) in [
            (DeckKey::Up, 0),
            (DeckKey::Down, 1),
            (DeckKey::Right, 8),
            (DeckKey::Left, 1),
            (DeckKey::PageDown, 8),
            (DeckKey::PageUp, 1),
            (DeckKey::End, n - POPUP_LINES),
            (DeckKey::Down, n - POPUP_LINES),
            (DeckKey::Home, 0),
        ] {
            assert!(InspectPopup::take_key(&mut open, key));
            assert_eq!(top(&open), want, "{key:?}");
        }
        assert_eq!(open.as_ref().unwrap().place(), format!("1-8/{n}"));

        // No other key gets through, and each way out closes only the window.
        for key in [DeckKey::Soft(1), DeckKey::Soft(4), DeckKey::Help, DeckKey::TypeChar('q')] {
            assert!(InspectPopup::take_key(&mut open, key) && open.is_some(), "{key:?}");
        }
        for key in [DeckKey::Esc, DeckKey::Back, DeckKey::Enter, DeckKey::Soft(0)] {
            let mut open = open.clone();
            assert!(InspectPopup::take_key(&mut open, key) && open.is_none(), "{key:?}");
            assert!(!InspectPopup::take_key(&mut open, key), "the view gets the next one");
        }
    }

    #[test]
    fn a_popup_takes_a_row_with_all_its_lines() {
        let items = [Kv::new("A", "1"), Kv::new("Notice", "not"), Kv::new("", "supported")];
        let mut nav = ListNav::detail();
        nav.set_len(items.len());
        let shown = |nav: &ListNav| {
            let p = InspectPopup::row(nav, &items).unwrap();
            (p.title, p.lines[0].text.clone())
        };
        assert_eq!(shown(&nav), ("A".into(), "1".into()));
        for sel in [1, 2] {
            nav.select(sel);
            assert_eq!(shown(&nav), ("Notice".into(), "not supported".into()));
        }
        assert!(InspectPopup::row(&nav, &[]).is_none());
    }

    #[test]
    fn a_popup_shows_bytes_with_their_characters() {
        let data: Vec<u8> = (0..20).map(|i| if i < 11 { b'A' + i } else { 0xE5 + i }).collect();
        let mut known = vec![true; 16];
        known[1] = false;
        let popup = InspectPopup::bytes_masked("Blk 000", &data, &known);
        let text: Vec<_> = popup.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            text,
            [
                "000: 41 ?? 43 44 45 46 47 48  |A?CDEFGH|",
                "008: 49 4A 4B F0 F1 F2 F3 F4  |IJK.....|",
                "010: F5 F6 F7 F8              |....|",
            ]
        );
        assert_eq!(popup.lines[2].cells.len(), 13);

        // The columns that `DeckPopup` puts the parts in.
        use crate::geometry::row_px;
        for b in 0..=255u8 {
            let cells = PopupLine::hex(0xDD8, &[Some(b); 8]).cells;
            assert!(row_px(&cells[0]) <= 30 && row_px(&cells[1]) <= 17, "{b:02X}");
            assert!(row_px(&cells[9]) <= 11, "{b:02X}");
        }
        let empty = InspectPopup::text("None", "");
        assert_eq!((empty.place().as_str(), empty.visible().len()), ("0-0/0", 0));
    }

    #[test]
    fn each_app_that_opens_a_popup_also_draws_it() {
        let apps = concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps");
        for app in std::fs::read_dir(apps).unwrap().map(|e| e.unwrap().path()) {
            let read = |f| std::fs::read_to_string(app.join(f)).unwrap_or_default();
            let opens = read("src/state.rs").contains("InspectPopup");
            if read("src/lib.rs").contains("cz_kit::window::") {
                assert!(include_str!("../ui/app.slint").contains("DeckInspect { }"));
            } else {
                assert_eq!(opens, read("ui/app.slint").contains("DeckInspect { }"), "{app:?}");
            }
        }
    }

    #[test]
    fn an_open_popup_leaves_only_the_way_back() {
        let view = Screen {
            softkeys: vec![Softkey::close(true), Softkey::new("QR"), Softkey::new("Save")],
            search_view: true,
            ..Default::default()
        };
        assert_eq!(view.clone().with_popup(&None), view);
        let s = view.with_popup(&Some(InspectPopup::bytes("Hex", b"kali")));
        let labels: Vec<_> = s.softkeys.iter().map(|k| k.label.as_str()).collect();
        assert_eq!(labels, ["Back", "", "", "", ""]);
        assert!(!s.search_view);
        assert!(s.text().ends_with("[Hex 1-1/1]\n000: 6B 61 6C 69              |kali|"));
    }
}
