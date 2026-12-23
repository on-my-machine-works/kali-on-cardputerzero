//! Wraps lines again for another width. The rows of the main screen and its scrollback go
//! through a `Wrapper` one by one, so a long scrollback is never in memory twice.
//!
//! This does what VTE does (its `doc/rewrap.txt`), and kitty mostly the same: rows that go
//! on in the next one are one line, also the line of the cursor and those below it, and the
//! cursor stays on its character. A shell that draws its prompt again after a change of the
//! size can leave a part of the old one, as it does there.

use crate::term::{Cell, SbRow, ATTR_SPACER, ATTR_WIDE, MAX_COLS, PADDING};

/// A column in a row, counted from the oldest one. The column can be past the text.
#[derive(Clone, Copy, Debug, Default)]
pub struct Place {
    pub row: usize,
    pub col: usize,
}

pub struct Wrapper<'a, 'b> {
    cols: usize,
    /// These stay on their characters. They are in the order of the old text, and those
    /// before `placed` have their new place.
    places: &'a mut [&'b mut Place],
    placed: usize,
    /// The number of the next old row, and of the new one that is not full yet.
    from: usize,
    row: usize,
    col: usize,
    out: SbRow,
}

const EMPTY: SbRow =
    SbRow { cells: [Cell::BLANK; MAX_COLS], cols: 0, wrapped: false, marks: 0, cmd_id: -1 };

impl<'a, 'b> Wrapper<'a, 'b> {
    pub fn new(cols: usize, places: &'a mut [&'b mut Place]) -> Self {
        Wrapper { cols, places, placed: 0, from: 0, row: 0, col: 0, out: EMPTY }
    }

    /// Adds an old row, which has text in its first `len` cells. `goes_on` says if the next
    /// row is a part of the same line. `done` gets the new rows that are full, unless `COUNT`
    /// asks only for the places.
    pub fn push<const COUNT: bool>(
        &mut self,
        old: &SbRow,
        mut len: usize,
        goes_on: bool,
        mut done: impl FnMut(usize, SbRow),
    ) {
        let cells = &old.cells[..usize::from(old.cols)];
        if cells.get(len).is_some_and(|c| c.attr & ATTR_SPACER != 0) {
            len += 1;
        }
        let mut marks = old.marks;
        let mut at = 0;
        while at < len {
            let mut n = (self.cols - self.col).min(len - at);
            if self.cols == 1 {
                // As in `put_cp`, every character is one column wide here.
                if cells[at].attr & ATTR_SPACER != 0 {
                    at += 1;
                    continue;
                }
            } else if n > 0 && at + n < len && cells[at + n].attr & ATTR_SPACER != 0 {
                n -= 1;
            }
            if n == 0 {
                if self.col < self.cols {
                    self.out.cells[self.col] = Cell { comb: PADDING, ..Cell::BLANK };
                }
                self.end_row::<COUNT>(true, &mut done);
                continue;
            }
            if self.col == 0 {
                self.out.cmd_id = old.cmd_id;
            }
            self.out.marks |= std::mem::take(&mut marks);
            if !COUNT {
                self.out.cells[self.col..self.col + n].copy_from_slice(&cells[at..at + n]);
                if self.cols == 1 {
                    self.out.cells[0].attr &= !ATTR_WIDE;
                }
            }
            self.place_before(at, at + n);
            self.col += n;
            at += n;
        }
        if !goes_on {
            if self.col == 0 {
                self.out.cmd_id = old.cmd_id;
            }
            self.out.marks |= marks;
            // The blanks after the text can have a background or a picture. They fill the row
            // and never start another one.
            let n = (self.cols - self.col).min(cells.len() - len);
            if !COUNT {
                self.out.cells[self.col..self.col + n].copy_from_slice(&cells[len..len + n]);
            }
            self.place_before(len, usize::MAX);
            self.end_row::<COUNT>(false, &mut done);
        }
        self.from += 1;
    }

    /// The places in the old row before column `end` have the character at `at` at the
    /// current place. Those left over from the row before were on its padding.
    fn place_before(&mut self, at: usize, end: usize) {
        while let Some(p) = self.places.get_mut(self.placed) {
            if (p.row, p.col) >= (self.from, end) {
                break;
            }
            let after = if p.row == self.from { p.col.saturating_sub(at) } else { 0 };
            **p = Place { row: self.row, col: (self.col + after).min(self.cols) };
            self.placed += 1;
        }
    }

    fn end_row<const COUNT: bool>(&mut self, wrapped: bool, done: &mut impl FnMut(usize, SbRow)) {
        if !COUNT {
            let cols = self.cols as u8;
            done(self.row, SbRow { cols, wrapped, ..std::mem::replace(&mut self.out, EMPTY) });
        }
        self.row += 1;
        self.col = 0;
    }

    /// Moves the places that are below all rows, and gives the number of new rows.
    pub fn finish(self) -> usize {
        for p in &mut self.places[self.placed..] {
            **p = Place { row: self.row + p.row - self.from, col: p.col.min(self.cols) };
        }
        self.row
    }
}
