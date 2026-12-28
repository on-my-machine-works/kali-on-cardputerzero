//! A whole screen as plain data: chrome (title, chips, softkeys, spinner)
//! plus one body (a table or a key/value detail).
//!
//! An app's state machine renders itself to a [`Screen`] with no Slint in
//! sight, so its tests can assert on what the user would see. The app's glue
//! then pushes it to the window with [`apply_screen!`](crate::apply_screen),
//! which fills `DeckChrome` and the `DeckView` global behind `DeckBody`.

use crate::model::{Chip, Kv, Row, Softkey, Tone};
use crate::nav::ListNav;

pub const TOAST_PX: u32 = 148;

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
}

impl Screen {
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

    /// Every piece of text on the body, for tests (`screen.text().contains(..)`).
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
        s
    }
}

/// Push a [`Screen`] to an app window. The app's `.slint` must import and
/// re-export `DeckChrome` and `DeckView` (and use `DeckBody`), and the Rust
/// module must have the generated `DeckChrome`, `DeckView`, `DeckRow`,
/// `DeckKv`, `DeckCol`, `DeckSoftkey`, `DeckChip` types in scope
/// (`slint::include_modules!()` does that).
#[macro_export]
macro_rules! apply_screen {
    ($ui:expr, $screen:expr) => {{
        use $crate::slint::ComponentHandle as _;
        let s: &$crate::screen::Screen = $screen;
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
}
