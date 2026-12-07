//! List selection that can never scroll off screen.
//!
//! This is cz-deck's `ensure-row-visible()` contract implemented once, in
//! Rust: every move re-derives `top` so `sel` is inside `top..top+rows`, and
//! widgets are handed only that window (`visible()`), so Slint never has to
//! scroll anything.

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

#[cfg(test)]
mod tests {
    use super::*;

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
