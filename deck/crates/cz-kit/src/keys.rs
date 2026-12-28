//! The cz-deck keyboard contract, shared by every app.
//!
//! A cz-deck app runs hosted under czctl, which forwards the panel's buttons by
//! the shell's wire contract (`flipper_ui::key`, read back by
//! `flipctl_app::Key::from_slint`), AND also supports `czctl` `Ctrl+K` Direct
//! Keyboard mode (`direct_kbd`) and `:8899` Web KVM / desktop Wayland input:
//!
//! * D-pad and F/Z/X/C arrive as arrow keys from czctl (or letters directly on
//!   desktop); soft keys 4..8 arrive as `z x c v b` from czctl or digits
//!   `4..8` directly on desktop, and as `F1..F5` for an app whose manifest has
//!   `fn_softkeys = true`.
//! * On a search/picker view (`KeyCtx::search_view == true`), pressing
//!   `Ctrl+K` or `/` returns [`DeckKey::Search`], and typing a target
//!   character in `czctl` `Ctrl+K` KBD mode (where czctl itself consumed
//!   `Ctrl+K` to toggle KBD mode) returns [`DeckKey::TypeChar`] so the inline
//!   input bar activates on the very first keystroke. The digits `4..8` are
//!   text there: czctl never forwards the panel's own keys as digits. The
//!   letters `z x c v b` are text only when [`letters_are_text`] says so.

use slint::platform::Key;

/// One normalised deck action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeckKey {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Back,
    Esc,
    /// Softkey slot 0..=4 (keys 4..=8).
    Soft(u8),
    /// Toggle quick-help overlay (`?` when not typing into an input field).
    Help,
    /// Focus the input bar (Ctrl+K, or `/` on a search view).
    Search,
    /// First character typed on a search view while `czctl` KBD mode is active.
    TypeChar(char),
}

/// What the focused screen is, as far as key mapping cares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyCtx {
    /// The compact input bar has keyboard focus: letters and digits are text.
    pub input_focused: bool,
    /// The current view is a search/filter view, so `/` or KBD typing opens input.
    pub search_view: bool,
}

fn is(text: &str, key: Key) -> bool {
    let c: char = key.into();
    let mut it = text.chars();
    it.next() == Some(c) && it.next().is_none()
}

fn is_target_lead(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '_')
}

/// Set by czctl for an app with `fn_softkeys = true`.
const FN_SOFTKEYS_ENV: &str = "FLIPCTL_FN_SOFTKEYS";

/// Whether `z x c v b` can only have been typed. Under czctl they are also what the
/// panel's soft keys send, unless it sends those as `F1..F5`.
pub fn letters_are_text() -> bool {
    use std::sync::OnceLock;
    static TEXT: OnceLock<bool> = OnceLock::new();
    *TEXT.get_or_init(|| {
        std::env::var_os("FLIPCTL_HOSTED").is_none() || std::env::var_os(FN_SOFTKEYS_ENV).is_some()
    })
}

/// The character that starts the input bar of a search view although the panel
/// contract has a key for it.
fn typed_lead(text: &str, letters: bool) -> Option<char> {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return None };
    match c.to_ascii_lowercase() {
        'a' | '4'..='8' => Some(c),
        'z' | 'x' | 'c' | 'v' | 'b' if letters => Some(c),
        _ => None,
    }
}

/// Map one Slint key event to a [`DeckKey`]. `None` means "not ours": let the
/// event continue (to the input bar's TextInput, typically).
pub fn map(text: &str, ctrl: bool, ctx: KeyCtx) -> Option<DeckKey> {
    map_with(text, ctrl, ctx, letters_are_text())
}

fn map_with(text: &str, ctrl: bool, ctx: KeyCtx, letters: bool) -> Option<DeckKey> {
    if is(text, Key::UpArrow) {
        return Some(DeckKey::Up);
    }
    if is(text, Key::DownArrow) {
        return Some(DeckKey::Down);
    }
    if is(text, Key::PageUp) {
        return Some(DeckKey::PageUp);
    }
    if is(text, Key::PageDown) {
        return Some(DeckKey::PageDown);
    }
    if is(text, Key::Escape) {
        return Some(DeckKey::Esc);
    }
    if ctrl && text.eq_ignore_ascii_case("k") {
        return Some(DeckKey::Search);
    }
    if ctx.input_focused {
        // Everything else is text for the input bar (Enter -> `accepted`).
        return None;
    }
    if ctrl {
        return None;
    }
    if is(text, Key::LeftArrow) {
        return Some(DeckKey::Left);
    }
    if is(text, Key::RightArrow) {
        return Some(DeckKey::Right);
    }
    if is(text, Key::Home) {
        return Some(DeckKey::Home);
    }
    if is(text, Key::End) {
        return Some(DeckKey::End);
    }
    if text == "\r" {
        return Some(DeckKey::Enter);
    }
    if is(text, Key::Backspace) {
        return Some(DeckKey::Back);
    }
    if text == "?" {
        return Some(DeckKey::Help);
    }
    if text == "/" && ctx.search_view {
        return Some(DeckKey::Search);
    }
    if ctx.search_view {
        if let Some(c) = typed_lead(text, letters) {
            return Some(DeckKey::TypeChar(c));
        }
    }
    use flipctl_app::Key as P;
    if let Some(panel_key) = P::from_slint(text) {
        return match panel_key {
            P::Up => Some(DeckKey::Up),
            P::Down => Some(DeckKey::Down),
            P::Left => Some(DeckKey::Left),
            P::Right => Some(DeckKey::Right),
            P::Ok => Some(DeckKey::Enter),
            P::Back => Some(DeckKey::Back),
            P::Ptt => None,
            soft => soft.soft_slot().map(|n| DeckKey::Soft(n as u8)),
        };
    }
    if ctx.search_view {
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if is_target_lead(c) {
                return Some(DeckKey::TypeChar(c));
            }
        }
    }
    None
}

/// The Slint text of a key, for tests and for synthesising events.
pub fn text_of(key: DeckKey) -> String {
    let k = |k: Key| -> String { char::from(k).to_string() };
    match key {
        DeckKey::Up => k(Key::UpArrow),
        DeckKey::Down => k(Key::DownArrow),
        DeckKey::Left => k(Key::LeftArrow),
        DeckKey::Right => k(Key::RightArrow),
        DeckKey::PageUp => k(Key::PageUp),
        DeckKey::PageDown => k(Key::PageDown),
        DeckKey::Home => k(Key::Home),
        DeckKey::End => k(Key::End),
        DeckKey::Enter => k(Key::Return),
        DeckKey::Back => k(Key::Backspace),
        DeckKey::Esc => k(Key::Escape),
        // The one form that is a soft key on every view.
        DeckKey::Soft(n) => k([Key::F1, Key::F2, Key::F3, Key::F4, Key::F5][usize::from(n.min(4))]),
        DeckKey::Help => "?".into(),
        DeckKey::Search => "k".into(),
        DeckKey::TypeChar(c) => c.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: KeyCtx = KeyCtx { input_focused: false, search_view: false };
    const SEARCH: KeyCtx = KeyCtx { input_focused: false, search_view: true };
    const TYPING: KeyCtx = KeyCtx { input_focused: true, search_view: true };

    #[test]
    fn panel_letters_navigate_when_idle() {
        for (t, k) in [
            ("f", DeckKey::Up),
            ("k", DeckKey::Up),
            ("w", DeckKey::Up),
            ("j", DeckKey::Down),
            ("s", DeckKey::Down),
        ] {
            assert_eq!(map(t, false, IDLE), Some(k), "{t}");
        }
        for (t, k) in [("h", DeckKey::Left), ("d", DeckKey::Right), ("l", DeckKey::Right)] {
            assert_eq!(map(t, false, IDLE), Some(k), "{t}");
        }
    }

    /// czctl forwards the panel's soft keys 4..8 as `z x c v b`: they must hit
    /// the slots under the hints, never move the selection.
    #[test]
    fn hosted_soft_keys_are_letters() {
        for (n, t) in ["z", "x", "c", "v", "b"].into_iter().enumerate() {
            assert_eq!(map(t, false, IDLE), Some(DeckKey::Soft(n as u8)), "{t}");
            assert_eq!(map(&t.to_uppercase(), false, IDLE), Some(DeckKey::Soft(n as u8)), "{t}");
        }
        let f = |k: Key| char::from(k).to_string();
        for (n, k) in [Key::F1, Key::F2, Key::F3, Key::F4, Key::F5].into_iter().enumerate() {
            assert_eq!(map(&f(k), false, IDLE), Some(DeckKey::Soft(n as u8)), "{k:?}");
        }
        assert_eq!(map("a", false, IDLE), None, "push-to-talk is not a deck key");
    }

    #[test]
    fn arrows_and_specials() {
        for key in [
            DeckKey::Up,
            DeckKey::Down,
            DeckKey::Left,
            DeckKey::Right,
            DeckKey::Enter,
            DeckKey::Back,
            DeckKey::Esc,
            DeckKey::PageUp,
            DeckKey::PageDown,
            DeckKey::Home,
            DeckKey::End,
        ] {
            assert_eq!(map(&text_of(key), false, IDLE), Some(key), "{key:?}");
        }
    }

    #[test]
    fn softkeys_4_to_8() {
        for n in 0..5u8 {
            assert_eq!(map(&text_of(DeckKey::Soft(n)), false, IDLE), Some(DeckKey::Soft(n)));
            assert_eq!(map(&(4 + n).to_string(), false, IDLE), Some(DeckKey::Soft(n)));
        }
        assert_eq!(map(" ", false, IDLE), Some(DeckKey::Enter));
        assert_eq!(map("q", false, IDLE), Some(DeckKey::Back));
        assert_eq!(map("q", false, TYPING), None);
        assert_eq!(map("3", false, IDLE), None);
        assert_eq!(map("9", false, IDLE), None);
    }

    #[test]
    fn search_shortcuts_and_direct_kbd_lead_char() {
        assert_eq!(map("k", true, IDLE), Some(DeckKey::Search));
        assert_eq!(map("/", false, IDLE), None);
        assert_eq!(map("/", false, SEARCH), Some(DeckKey::Search));
        assert_eq!(map("1", false, SEARCH), Some(DeckKey::TypeChar('1')));
        assert_eq!(map("g", false, SEARCH), Some(DeckKey::TypeChar('g')));
    }

    #[test]
    fn a_search_view_types_the_leads_that_are_keys_elsewhere() {
        for t in ["a", "A", "4", "5", "6", "7", "8"] {
            let c = t.chars().next().unwrap();
            for letters in [false, true] {
                assert_eq!(map_with(t, false, SEARCH, letters), Some(DeckKey::TypeChar(c)), "{t}");
            }
        }
        for (n, t) in ["z", "x", "c", "v", "b"].into_iter().enumerate() {
            let c = t.chars().next().unwrap();
            assert_eq!(map_with(t, false, SEARCH, true), Some(DeckKey::TypeChar(c)), "{t}");
            let soft = Some(DeckKey::Soft(n as u8));
            assert_eq!(map_with(t, false, SEARCH, false), soft, "{t}: the panel's key sends it too");
            assert_eq!(map_with(t, false, IDLE, true), soft, "{t}");
        }
        assert_eq!(map("`", false, SEARCH), None, "push-to-talk starts no target");
        for n in 0..5u8 {
            for letters in [false, true] {
                let f_key = text_of(DeckKey::Soft(n));
                assert_eq!(map_with(&f_key, false, SEARCH, letters), Some(DeckKey::Soft(n)));
            }
        }
        assert_eq!(map("k", false, SEARCH), Some(DeckKey::Up));
        assert_eq!(map("q", false, SEARCH), Some(DeckKey::Back));
        assert_eq!(map(" ", false, SEARCH), Some(DeckKey::Enter));
    }

    #[test]
    fn typing_keeps_letters_and_digits_as_text() {
        for t in ["f", "x", "k", "j", "z", "c", "4", "8", "/"] {
            assert_eq!(map(t, false, TYPING), None, "{t}");
        }
        assert_eq!(map(&text_of(DeckKey::Up), false, TYPING), Some(DeckKey::Up));
        assert_eq!(map(&text_of(DeckKey::Esc), false, TYPING), Some(DeckKey::Esc));
        assert_eq!(map(&text_of(DeckKey::Back), false, TYPING), None);
        assert_eq!(map(&text_of(DeckKey::Left), false, TYPING), None);
        assert_eq!(map("?", false, IDLE), Some(DeckKey::Help));
        assert_eq!(map("?", false, TYPING), None);
        assert_eq!(text_of(DeckKey::Help), "?");
    }
}
