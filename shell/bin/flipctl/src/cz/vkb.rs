//! Typing into a Flipper One app's own on-screen keyboard from the CardputerZero's
//! keyboard. The app draws the keyboard and reads only arrows and Ok, so each typed
//! character is turned into the moves that pick it on that keyboard; a copy of the
//! keyboard's state here says where its cursor is.

use flipper_ui::evdev::TypedEvent;
use flipper_ui::key::FlipperKey;
use flipper_ui::keyboard::{Focus, Grid, Kind, Layout, Shift};

/// A cell's centre, in halves of a pixel, as the keyboard itself measures it to snap
/// Up and Down to the nearest column.
fn center_2x(grid: &Grid, row: usize, col: usize) -> i32 {
    let w = grid.rows.get(row).and_then(|r| r.get(col)).map_or(0, |c| c.width());
    2 * grid.cell_x(row, col) + w
}

/// Shadow state machine translating CardputerZero's physical 46-key QWERTY keyboard
/// into synchronous `Up`/`Down`/`Left`/`Right`/`Ok` sequences for precompiled upstream
/// Flipper `.AppImage` bundles (such as `Browser`) that render Flipper One's on-screen
/// virtual keyboard (`TextInput` starting at `Layout::Abc`, `Focus::Keys`, `row = 1`, `col = 0`).
#[derive(Clone, Debug)]
pub struct UpstreamVkb {
    layout: Layout,
    shift: Shift,
    focus: Focus,
    row: usize,
    col: usize,
    last_shift_tap: Option<std::time::Instant>,
}

impl Default for UpstreamVkb {
    fn default() -> Self {
        Self::new()
    }
}

impl UpstreamVkb {
    pub const fn new() -> Self {
        Self {
            layout: Layout::Abc,
            shift: Shift::Off,
            focus: Focus::Keys,
            row: 1,
            col: 0,
            last_shift_tap: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    fn align_col(grid: &Grid, row: usize) -> usize {
        usize::from(grid.rows.get(row).and_then(|r| r.first()).is_some_and(|c| c.wide))
    }

    fn ensure_keys_focus(&mut self, out: &mut Vec<FlipperKey>) {
        match self.focus {
            Focus::Keys => {}
            Focus::Field => {
                out.push(FlipperKey::Down);
                self.focus = Focus::Keys;
                let grid = Grid::new(self.layout);
                let x = center_2x(&grid, self.row, self.col);
                self.row = 0;
                self.col = grid.closest_col(0, x);
            }
            Focus::Tab123 | Focus::TabBackspace => {
                out.push(FlipperKey::Up);
                self.focus = Focus::Keys;
            }
        }
    }

    fn step_horiz(&mut self, len: usize, target_col: usize, out: &mut Vec<FlipperKey>) {
        if len == 0 || self.col == target_col {
            return;
        }
        let right_steps = (target_col + len - self.col) % len;
        let left_steps = (self.col + len - target_col) % len;
        if right_steps <= left_steps {
            out.extend(std::iter::repeat_n(FlipperKey::Right, right_steps));
        } else {
            out.extend(std::iter::repeat_n(FlipperKey::Left, left_steps));
        }
        self.col = target_col;
    }

    fn move_to_cell(&mut self, target_row: usize, target_col: usize, out: &mut Vec<FlipperKey>) {
        self.ensure_keys_focus(out);
        let grid = Grid::new(self.layout);
        if self.row != target_row {
            let cur_len = grid.rows[self.row].len();
            let c_align = Self::align_col(&grid, self.row);
            self.step_horiz(cur_len, c_align, out);
            while self.row < target_row {
                out.push(FlipperKey::Down);
                self.row += 1;
                self.col = Self::align_col(&grid, self.row);
            }
            while self.row > target_row {
                out.push(FlipperKey::Up);
                self.row -= 1;
                self.col = Self::align_col(&grid, self.row);
            }
        }
        let dst_len = grid.rows[target_row].len();
        self.step_horiz(dst_len, target_col, out);
    }

    fn switch_layout(&mut self, want: Layout, out: &mut Vec<FlipperKey>) {
        if self.layout == want {
            return;
        }
        match (self.layout, want) {
            (Layout::Sym, Layout::Sym2) | (Layout::Sym2, Layout::Sym) => {
                self.move_to_cell(1, 0, out);
                out.push(FlipperKey::Ok);
                self.layout = want;
            }
            (Layout::Abc, Layout::Sym) | (Layout::Abc, Layout::Sym2) => {
                self.move_to_cell(3, 2, out);
                out.extend([FlipperKey::Down, FlipperKey::Ok, FlipperKey::Up]);
                self.layout = Layout::Sym;
                self.focus = Focus::Keys;
                self.row = 2;
                self.col = 2;
                if want == Layout::Sym2 {
                    self.move_to_cell(1, 0, out);
                    out.push(FlipperKey::Ok);
                    self.layout = Layout::Sym2;
                }
            }
            (Layout::Sym | Layout::Sym2, Layout::Abc) => {
                self.move_to_cell(2, 2, out);
                out.extend([FlipperKey::Down, FlipperKey::Ok, FlipperKey::Up]);
                self.layout = Layout::Abc;
                self.focus = Focus::Keys;
                self.row = 2;
                self.col = 2;
            }
            _ => {}
        }
    }

    fn find_in_layout(layout: Layout, needle: &str) -> Option<(usize, usize)> {
        let grid = Grid::new(layout);
        for (r, row) in grid.rows.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                if cell.kind == Kind::Char && cell.text == needle {
                    return Some((r, c));
                }
            }
        }
        None
    }

    /// Emit synchronous `FlipperKey` steps to type `ch` into an upstream virtual keyboard.
    pub fn type_char(&mut self, ch: char) -> Vec<FlipperKey> {
        let mut out = Vec::new();
        if ch == ' ' {
            self.switch_layout(Layout::Abc, &mut out);
            self.move_to_cell(3, 12, &mut out);
            out.push(FlipperKey::Ok);
            return out;
        }
        if ch.is_ascii_alphabetic() {
            let want_upper = ch.is_ascii_uppercase();
            let lower = ch.to_ascii_lowercase();
            let mut buf = [0u8; 4];
            let s = lower.encode_utf8(&mut buf);
            self.switch_layout(Layout::Abc, &mut out);
            if want_upper && self.shift == Shift::Off {
                if let Some(prev) = self.last_shift_tap {
                    let guard = std::time::Duration::from_millis(
                        u64::from(flipper_ui::theme::timing::KB_DOUBLE_MS as u32) + 15,
                    );
                    if let Some(rem) = guard.checked_sub(prev.elapsed()) {
                        std::thread::sleep(rem);
                    }
                }
                self.move_to_cell(3, 0, &mut out);
                out.push(FlipperKey::Ok);
                self.last_shift_tap = Some(std::time::Instant::now());
                self.shift = Shift::Once;
            } else if !want_upper && self.shift != Shift::Off {
                if let Some(prev) = self.last_shift_tap {
                    let guard = std::time::Duration::from_millis(
                        u64::from(flipper_ui::theme::timing::KB_DOUBLE_MS as u32) + 15,
                    );
                    if let Some(rem) = guard.checked_sub(prev.elapsed()) {
                        std::thread::sleep(rem);
                    }
                }
                self.move_to_cell(3, 0, &mut out);
                out.push(FlipperKey::Ok);
                self.last_shift_tap = Some(std::time::Instant::now());
                self.shift = Shift::Off;
            }
            if let Some((r, c)) = Self::find_in_layout(Layout::Abc, s) {
                self.move_to_cell(r, c, &mut out);
                out.push(FlipperKey::Ok);
                if self.shift == Shift::Once {
                    self.shift = Shift::Off;
                }
            }
            return out;
        }

        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        let search_order = match self.layout {
            Layout::Abc => [Layout::Abc, Layout::Sym, Layout::Sym2],
            Layout::Sym => [Layout::Sym, Layout::Sym2, Layout::Abc],
            Layout::Sym2 => [Layout::Sym2, Layout::Sym, Layout::Abc],
        };
        for lay in search_order {
            if let Some((r, c)) = Self::find_in_layout(lay, s) {
                self.switch_layout(lay, &mut out);
                self.move_to_cell(r, c, &mut out);
                out.push(FlipperKey::Ok);
                break;
            }
        }
        out
    }

    /// Emit synchronous `FlipperKey` steps to delete `count` characters via `TabBackspace`.
    pub fn backspace_n(&mut self, count: usize) -> Vec<FlipperKey> {
        if count == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let last_row = Grid::new(self.layout).rows.len() - 1;
        self.move_to_cell(last_row, 9, &mut out);
        out.push(FlipperKey::Down);
        out.extend(std::iter::repeat_n(FlipperKey::Ok, count));
        out.push(FlipperKey::Up);
        self.focus = Focus::Keys;
        self.row = last_row;
        self.col = 9;
        out
    }

    /// Keep shadow state in sync when the user also presses manual D-pad arrows.
    pub fn observe_manual_key(&mut self, key: FlipperKey) {
        let grid = Grid::new(self.layout);
        match self.focus {
            Focus::Field => {
                if key == FlipperKey::Down {
                    self.focus = Focus::Keys;
                    let x = center_2x(&grid, self.row, self.col);
                    self.row = 0;
                    self.col = grid.closest_col(0, x);
                }
            }
            Focus::Tab123 | Focus::TabBackspace => match key {
                FlipperKey::Up => self.focus = Focus::Keys,
                FlipperKey::Down => {
                    self.focus = Focus::Keys;
                    let x = center_2x(&grid, self.row, self.col);
                    self.row = 0;
                    self.col = grid.closest_col(0, x);
                }
                FlipperKey::Ok if self.focus == Focus::Tab123 => {
                    self.layout =
                        if self.layout == Layout::Abc { Layout::Sym } else { Layout::Abc };
                    let next_grid = Grid::new(self.layout);
                    self.row = self.row.min(next_grid.rows.len().saturating_sub(1));
                    self.col = self.col.min(next_grid.rows[self.row].len().saturating_sub(1));
                }
                _ => {}
            },
            Focus::Keys => {
                let len = grid.rows.get(self.row).map_or(1, Vec::len).max(1);
                match key {
                    FlipperKey::Left => self.col = (self.col + len - 1) % len,
                    FlipperKey::Right => self.col = (self.col + 1) % len,
                    FlipperKey::Up => {
                        if self.row == 0 {
                            self.focus = Focus::Field;
                        } else {
                            let x = center_2x(&grid, self.row, self.col);
                            self.row -= 1;
                            self.col = grid.closest_col(self.row, x);
                        }
                    }
                    FlipperKey::Down => {
                        let last = grid.rows.len().saturating_sub(1);
                        if self.row == last {
                            if self.col <= 3 {
                                self.focus = Focus::Tab123;
                            } else if self.col >= 8 {
                                self.focus = Focus::TabBackspace;
                            } else {
                                let x = center_2x(&grid, self.row, self.col);
                                self.row = 0;
                                self.col = grid.closest_col(0, x);
                            }
                        } else {
                            let x = center_2x(&grid, self.row, self.col);
                            self.row += 1;
                            self.col = grid.closest_col(self.row, x);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// A Web KVM key, while an app shows its own keyboard: typed into it, or Tab, which
/// leaves the app for the deck. `None` for a key that does nothing here.
#[cfg(feature = "remote")]
pub fn from_remote(evdev: u16, ch: Option<char>) -> Option<Result<TypedEvent, Leave>> {
    use flipper_ui::key::code;
    Some(Ok(match evdev {
        code::KEY_TAB => return Some(Err(Leave)),
        code::KEY_ESC => TypedEvent::Esc,
        code::KEY_BACKSPACE => TypedEvent::Backspace,
        KEY_DELETE => TypedEvent::Delete,
        code::KEY_ENTER | code::KEY_KPENTER => TypedEvent::Enter,
        code::KEY_LEFT => TypedEvent::Left,
        code::KEY_RIGHT => TypedEvent::Right,
        code::KEY_UP => TypedEvent::Up,
        code::KEY_DOWN => TypedEvent::Down,
        _ => TypedEvent::Char(ch.filter(|c| !c.is_control())?),
    }))
}

/// Tab from the Web KVM: the app goes to the deck.
#[cfg(feature = "remote")]
#[derive(Debug, PartialEq, Eq)]
pub struct Leave;

/// The Linux key code for Delete.
#[cfg(feature = "remote")]
const KEY_DELETE: u16 = 111;

impl UpstreamVkb {
    /// The keys to tap on the app's keyboard for one typed event, and the copy kept
    /// in step with them. `None` for an event the keyboard has no use for.
    pub fn keys_for(&mut self, typed: TypedEvent) -> Option<Vec<FlipperKey>> {
        Some(match typed {
            TypedEvent::Char(ch) => self.type_char(ch),
            TypedEvent::Backspace | TypedEvent::Delete => self.backspace_n(1),
            // Ctrl+U clears the line: more backspaces than the field holds.
            TypedEvent::CtrlChar('u') => self.backspace_n(80),
            TypedEvent::Enter => vec![FlipperKey::Run],
            TypedEvent::Esc => vec![FlipperKey::Escape],
            TypedEvent::Up | TypedEvent::Down | TypedEvent::Left | TypedEvent::Right => {
                let key = match typed {
                    TypedEvent::Up => FlipperKey::Up,
                    TypedEvent::Down => FlipperKey::Down,
                    TypedEvent::Left => FlipperKey::Left,
                    _ => FlipperKey::Right,
                };
                self.observe_manual_key(key);
                vec![key]
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flipper_ui::keyboard::{TextInput, Typed};

    #[test]
    fn upstream_vkb_translator_types_urls_symbols_digits_caps_and_backspaces_exact() {
        let mut target = TextInput::keys("Address");
        let mut vkb = UpstreamVkb::new();
        let sample = "https://10.0.0.1:8080/Kali_Test?q=A+B&x=[1]#okX";

        for ch in sample.chars() {
            for k in vkb.type_char(ch) {
                target.key(k, true);
            }
        }
        for k in vkb.backspace_n(1) {
            target.key(k, true);
        }

        let mut acc = String::new();
        for ev in target.take_typed() {
            match ev {
                Typed::Text(s) => acc.push_str(&s),
                Typed::Backspace => {
                    acc.pop();
                }
                _ => {}
            }
        }
        assert_eq!(acc, "https://10.0.0.1:8080/Kali_Test?q=A+B&x=[1]#ok");
    }

    /// Typing through `keys_for` gives what the app's keyboard would have typed,
    /// arrows moved by hand on the way included: the copy follows them.
    #[test]
    fn typed_events_type_into_the_apps_keyboard() {
        let mut target = TextInput::keys("Address");
        let mut vkb = UpstreamVkb::new();
        let mut tap = |vkb: &mut UpstreamVkb, t: TypedEvent| {
            for k in vkb.keys_for(t).expect("used") {
                target.key(k, true);
            }
        };
        for ch in "ab".chars() {
            tap(&mut vkb, TypedEvent::Char(ch));
        }
        tap(&mut vkb, TypedEvent::Down);
        tap(&mut vkb, TypedEvent::Right);
        tap(&mut vkb, TypedEvent::Char('Z'));
        tap(&mut vkb, TypedEvent::Char('9'));
        tap(&mut vkb, TypedEvent::Delete);
        tap(&mut vkb, TypedEvent::Char('!'));
        let mut acc = String::new();
        for ev in target.take_typed() {
            match ev {
                Typed::Text(s) => acc.push_str(&s),
                Typed::Backspace => {
                    acc.pop();
                }
                _ => {}
            }
        }
        assert_eq!(acc, "abZ!");
    }

    #[test]
    fn enter_and_escape_are_the_apps_own_keys() {
        let mut vkb = UpstreamVkb::new();
        assert_eq!(vkb.keys_for(TypedEvent::Enter), Some(vec![FlipperKey::Run]));
        assert_eq!(vkb.keys_for(TypedEvent::Esc), Some(vec![FlipperKey::Escape]));
        assert_eq!(vkb.keys_for(TypedEvent::Home), None);
        assert_eq!(vkb.keys_for(TypedEvent::CtrlChar('k')), None);
    }

    #[test]
    fn ctrl_u_clears_the_line() {
        let mut vkb = UpstreamVkb::new();
        let keys = vkb.keys_for(TypedEvent::CtrlChar('u')).unwrap();
        assert_eq!(keys.iter().filter(|k| **k == FlipperKey::Ok).count(), 80);
    }

    #[cfg(feature = "remote")]
    #[test]
    fn web_kvm_keys_map_to_typed_events() {
        use flipper_ui::key::code;
        assert_eq!(from_remote(code::KEY_TAB, None), Some(Err(Leave)));
        assert_eq!(from_remote(code::KEY_ESC, None), Some(Ok(TypedEvent::Esc)));
        assert_eq!(from_remote(code::KEY_BACKSPACE, None), Some(Ok(TypedEvent::Backspace)));
        assert_eq!(from_remote(KEY_DELETE, None), Some(Ok(TypedEvent::Delete)));
        assert_eq!(from_remote(code::KEY_KPENTER, None), Some(Ok(TypedEvent::Enter)));
        assert_eq!(from_remote(code::KEY_UP, None), Some(Ok(TypedEvent::Up)));
        assert_eq!(from_remote(30, Some('a')), Some(Ok(TypedEvent::Char('a'))));
        assert_eq!(from_remote(30, Some('\u{7}')), None, "a control character is not typed");
        assert_eq!(from_remote(58, None), None, "Caps Lock types nothing");
    }
}
