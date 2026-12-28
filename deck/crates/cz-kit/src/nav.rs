//! List selection that can never scroll off screen.
//!
//! This is cz-deck's `ensure-row-visible()` contract implemented once, in
//! Rust: every move re-derives `top` so `sel` is inside `top..top+rows`, and
//! widgets are handed only that window (`visible()`), so Slint never has to
//! scroll anything.

use crate::keys::DeckKey;

/// Selection + scroll window over a list of `len` items, `rows` visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListNav {
    pub len: usize,
    pub sel: usize,
    pub top: usize,
    pub rows: usize,
}

impl ListNav {
    pub const fn new(rows: usize) -> Self {
        Self { len: 0, sel: 0, top: 0, rows: if rows == 0 { 1 } else { rows } }
    }

    /// Two-line rich table bodies: 4 rows @ 28px.
    pub const fn table() -> Self {
        Self::new(crate::geometry::TABLE_ROWS)
    }

    /// Single-line compact table bodies: 5 rows @ 22px.
    pub const fn compact_table() -> Self {
        Self::new(crate::geometry::COMPACT_ROWS)
    }

    /// Detail bodies: 9 lines @ 12px.
    pub const fn detail() -> Self {
        Self::new(crate::geometry::DETAIL_LINES)
    }

    /// Change the item count, keeping the selection on the same index when
    /// possible (live tables grow under the cursor).
    pub fn set_len(&mut self, len: usize) {
        self.len = len;
        if len == 0 {
            self.sel = 0;
            self.top = 0;
        } else if self.sel >= len {
            self.sel = len - 1;
        }
        self.ensure_visible();
    }

    /// The list got a new item at the front and is now `len` long. A cursor that has left
    /// the top stays on its item, on the same line of the screen.
    pub fn pushed_front(&mut self, len: usize) {
        if self.sel > 0 {
            self.moved(self.sel + 1, len);
        } else {
            self.set_len(len);
        }
    }

    /// The selected item is now at `to` in a list of `len`. It stays selected, on the same line
    /// of the screen when that is possible.
    pub fn moved(&mut self, to: usize, len: usize) {
        let line = self.sel - self.top;
        self.sel = to;
        self.top = to.saturating_sub(line);
        self.set_len(len);
    }

    pub fn up(&mut self) -> bool {
        self.select(self.sel.saturating_sub(1))
    }

    pub fn down(&mut self) -> bool {
        self.select(self.sel + 1)
    }

    pub fn page_up(&mut self) -> bool {
        self.select(self.sel.saturating_sub(self.rows))
    }

    pub fn page_down(&mut self) -> bool {
        self.select(self.sel + 1 + self.rows - 1)
    }

    pub fn home(&mut self) -> bool {
        self.select(0)
    }

    pub fn end(&mut self) -> bool {
        self.select(self.len.saturating_sub(1))
    }

    pub fn key(&mut self, key: DeckKey) -> bool {
        match key {
            DeckKey::Up => self.up(),
            DeckKey::Down => self.down(),
            DeckKey::PageUp => self.page_up(),
            DeckKey::PageDown => self.page_down(),
            DeckKey::Home => self.home(),
            DeckKey::End => self.end(),
            _ => return false,
        };
        true
    }

    /// Select `i` (clamped). Returns whether anything changed.
    pub fn select(&mut self, i: usize) -> bool {
        let before = (self.sel, self.top);
        self.sel = if self.len == 0 { 0 } else { i.min(self.len - 1) };
        self.ensure_visible();
        before != (self.sel, self.top)
    }

    /// Scroll so the selected row is inside the window.
    pub fn ensure_visible(&mut self) {
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + self.rows {
            self.top = self.sel + 1 - self.rows;
        }
        let max_top = self.len.saturating_sub(self.rows);
        if self.top > max_top {
            self.top = max_top;
        }
    }

    /// Index range of the visible window.
    pub fn visible(&self) -> std::ops::Range<usize> {
        self.top..(self.top + self.rows).min(self.len)
    }

    /// Selected index relative to the window (what widgets call `selected`),
    /// or -1 when empty.
    pub fn sel_in_window(&self) -> i32 {
        if self.len == 0 {
            -1
        } else {
            (self.sel - self.top) as i32
        }
    }

    /// The visible slice of `items`.
    pub fn window<'a, T>(&self, items: &'a [T]) -> &'a [T] {
        let r = self.visible();
        &items[r.start.min(items.len())..r.end.min(items.len())]
    }

    pub fn selected<'a, T>(&self, items: &'a [T]) -> Option<&'a T> {
        if self.len == 0 {
            None
        } else {
            items.get(self.sel)
        }
    }
}

impl Default for ListNav {
    fn default() -> Self {
        Self::table()
    }
}

/// Modal-safe stage and overlay back-stack (`Preflight -> Home -> Detail -> Advanced`
/// plus `Help` / `TxConfirm` overlays).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewStack<V> {
    stack: Vec<V>,
}

impl<V: Copy + Eq> ViewStack<V> {
    pub fn new(root: V) -> Self {
        Self { stack: vec![root] }
    }

    pub fn current(&self) -> V {
        *self.stack.last().expect("ViewStack is always non-empty")
    }

    pub fn root(&self) -> V {
        self.stack[0]
    }

    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    pub fn at_root(&self) -> bool {
        self.stack.len() <= 1
    }

    pub fn contains(&self, view: V) -> bool {
        self.stack.contains(&view)
    }

    /// Push `view` onto the stack (no-op if already on top).
    pub fn push(&mut self, view: V) {
        if self.current() != view {
            self.stack.push(view);
        }
    }

    /// Toggle a modal overlay (e.g. `Help`): pops if currently on top above
    /// root, otherwise pushes it.
    pub fn toggle(&mut self, modal: V) {
        if self.current() == modal && !self.at_root() {
            self.stack.pop();
        } else {
            self.push(modal);
        }
    }

    /// Replace the entire stack with a single root view (e.g. switching root
    /// tabs or entering `Home` from `Preflight`).
    pub fn reset(&mut self, root: V) {
        self.stack.clear();
        self.stack.push(root);
    }

    /// Replace the current top view in-place without changing depth.
    pub fn replace_top(&mut self, view: V) {
        if let Some(last) = self.stack.last_mut() {
            *last = view;
        }
    }

    /// Replace occurrences of `target` anywhere in the stack with `replacement`
    /// without disturbing modal overlays pushed above it.
    pub fn replace_in_place(&mut self, target: V, replacement: V) -> bool {
        let mut changed = false;
        for entry in &mut self.stack {
            if *entry == target {
                *entry = replacement;
                changed = true;
            }
        }
        changed
    }

    /// Pop one level when deeper than root. Returns `false` if already at root.
    pub fn pop(&mut self) -> bool {
        if self.stack.len() > 1 {
            self.stack.pop();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    enum Stage {
        Preflight,
        Home,
        ReadWait,
        Detail,
        Advanced,
        TxConfirm,
        Help,
    }

    #[test]
    fn new_items_at_the_front_do_not_move_the_cursor_off_its_item() {
        let mut nav = ListNav::table();
        let mut items: Vec<u32> = Vec::new();
        for n in 0..9 {
            items.insert(0, n);
            nav.pushed_front(items.len());
            assert_eq!(nav.sel, 0, "at the top it follows the newest");
        }
        nav.down();
        let (held, line) = (items[nav.sel], nav.sel_in_window());
        for n in 9..15 {
            items.insert(0, n);
            nav.pushed_front(items.len());
            assert_eq!(items[nav.sel], held);
        }
        assert_eq!(nav.sel_in_window(), line);

        // A full list loses its last item, and with it a cursor on that item.
        nav.end();
        items.insert(0, 15);
        items.pop();
        nav.pushed_front(items.len());
        assert_eq!(nav.sel, items.len() - 1);
    }

    #[test]
    fn view_stack_unwinds_nested_modals_deterministically() {
        let mut s = ViewStack::new(Stage::Preflight);
        assert!(s.at_root());
        assert!(!s.pop());

        s.reset(Stage::Home);
        s.push(Stage::Detail);
        s.push(Stage::Advanced);
        s.push(Stage::TxConfirm);
        s.toggle(Stage::Help);
        assert_eq!(s.current(), Stage::Help);
        assert_eq!(s.depth(), 5);

        s.toggle(Stage::Help);
        assert_eq!(s.current(), Stage::TxConfirm);
        assert!(s.pop());
        assert_eq!(s.current(), Stage::Advanced);
        assert!(s.pop());
        assert_eq!(s.current(), Stage::Detail);
        assert!(s.pop());
        assert_eq!(s.current(), Stage::Home);
        assert!(s.at_root());
        assert!(!s.pop());
    }

    #[test]
    fn view_stack_replace_in_place_preserves_open_modal() {
        let mut s = ViewStack::new(Stage::Home);
        s.push(Stage::ReadWait);
        s.toggle(Stage::Help);
        assert!(s.replace_in_place(Stage::ReadWait, Stage::Detail));
        assert_eq!(s.current(), Stage::Help);
        assert!(s.pop());
        assert_eq!(s.current(), Stage::Detail);
        assert!(s.pop());
        assert_eq!(s.current(), Stage::Home);
    }

    #[test]
    fn selection_never_leaves_window() {
        let mut n = ListNav::table();
        n.set_len(23);
        for _ in 0..40 {
            n.down();
            assert!(n.visible().contains(&n.sel), "{n:?}");
            assert!((0..4).contains(&n.sel_in_window()));
        }
        assert_eq!(n.sel, 22);
        assert_eq!(n.top, 19);
        for _ in 0..40 {
            n.up();
            assert!(n.visible().contains(&n.sel));
        }
        assert_eq!((n.sel, n.top), (0, 0));

        let mut c = ListNav::compact_table();
        c.set_len(12);
        c.end();
        assert_eq!((c.sel, c.top), (11, 7));
        assert_eq!(c.visible(), 7..12);
    }

    #[test]
    fn paging_and_shrink() {
        let mut n = ListNav::table();
        n.set_len(12);
        n.page_down();
        assert_eq!(n.sel, 4);
        n.end();
        assert_eq!((n.sel, n.top), (11, 8));
        n.set_len(3);
        assert_eq!((n.sel, n.top), (2, 0));
        n.set_len(0);
        assert_eq!(n.sel_in_window(), -1);
        assert_eq!(n.visible(), 0..0);
        assert!(!n.down());
    }

    #[test]
    fn every_list_key_moves_and_no_other() {
        let mut n = ListNav::table();
        n.set_len(12);
        for (key, sel) in [
            (DeckKey::Down, 1),
            (DeckKey::PageDown, 5),
            (DeckKey::End, 11),
            (DeckKey::PageDown, 11),
            (DeckKey::PageUp, 7),
            (DeckKey::Up, 6),
            (DeckKey::Home, 0),
            (DeckKey::Up, 0),
        ] {
            assert!(n.key(key));
            assert_eq!(n.sel, sel, "{key:?}");
        }
        assert!(!n.key(DeckKey::Enter) && !n.key(DeckKey::Left));
    }

    #[test]
    fn window_slices() {
        let items: Vec<u32> = (0..9).collect();
        let mut n = ListNav::table();
        n.set_len(items.len());
        n.select(7);
        assert_eq!(n.window(&items), &[4, 5, 6, 7]);
        n.end();
        assert_eq!(n.window(&items), &[5, 6, 7, 8]);
        assert_eq!(n.selected(&items), Some(&8));
    }
}
