//! The zero-width characters that belong to a cell: combining marks, variation selectors,
//! joiners. They have no column, so a cell only names a list of them that all the cells
//! with the same marks share. The number goes where the cell goes, and a cell without marks
//! costs nothing.
//!
//! They never change the width of their character. U+FE0F and ZWJ can make one emoji of
//! narrow or several characters, but programs count columns with `wcwidth`, which knows
//! nothing about it.

use std::collections::HashMap;

/// The most marks on one character. Text needs fewer: a flag from tag characters has 6. An
/// endless row of them must not fill the memory.
pub const MARKS_MAX: usize = 8;
/// The most different lists of a terminal, which take about 400 KB. Text in one script needs
/// a few hundred.
pub const LISTS_MAX: usize = 4096;

/// The marks in the order they came, then zeros.
type List = [u32; MARKS_MAX];

#[derive(Default)]
pub struct Marks {
    /// The list with number `id` is at `id - 1`: 0 means no marks.
    lists: Vec<List>,
    ids: HashMap<List, u16>,
    free: Vec<u16>,
    /// New lists to refuse before `full` asks to look for unused ones again. The search reads
    /// every cell, so it must stay rare when all lists are in use.
    wait: usize,
}

impl Marks {
    pub fn get(&self, id: u16) -> &[u32] {
        let list = usize::from(id).checked_sub(1).and_then(|n| self.lists.get(n));
        list.map_or(&[], |l| &l[..l.iter().position(|&m| m == 0).unwrap_or(MARKS_MAX)])
    }

    /// The number of the list `id` with `mark` after it. Past a limit the mark is dropped.
    pub fn add(&mut self, id: u16, mark: u32) -> u16 {
        let old = self.get(id);
        let n = old.len();
        if n == MARKS_MAX {
            return id;
        }
        let mut list = [0; MARKS_MAX];
        list[..n].copy_from_slice(old);
        list[n] = mark;
        if let Some(&known) = self.ids.get(&list) {
            return known;
        }
        let new = match self.free.pop() {
            Some(new) => {
                self.lists[usize::from(new) - 1] = list;
                new
            }
            None if self.lists.len() < LISTS_MAX => {
                self.lists.push(list);
                self.lists.len() as u16
            }
            None => {
                self.wait = self.wait.saturating_sub(1);
                return id;
            }
        };
        self.ids.insert(list, new);
        new
    }

    /// Time to call `keep`: there is no room for another list.
    pub fn full(&self) -> bool {
        self.lists.len() >= LISTS_MAX && self.free.is_empty() && self.wait == 0
    }

    /// Frees the lists that no cell uses. `used` has the numbers of all cells.
    pub fn keep(&mut self, used: impl Iterator<Item = u16>) {
        let mut keep = vec![false; usize::from(u16::MAX) + 1];
        used.for_each(|id| keep[usize::from(id)] = true);
        self.ids.retain(|_, id| keep[usize::from(*id)]);
        self.free = (1..=self.lists.len() as u16).filter(|&id| !keep[usize::from(id)]).collect();
        let few = LISTS_MAX / 4;
        self.wait = if self.free.len() < few { few } else { 0 };
    }

    /// The memory it holds, for the tests.
    #[allow(dead_code)]
    pub fn bytes(&self) -> usize {
        let entry = std::mem::size_of::<(List, u16)>() + 1;
        self.lists.capacity() * std::mem::size_of::<List>()
            + self.ids.capacity() * entry
            + self.free.capacity() * std::mem::size_of::<u16>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::{Term, SB_CAP};

    #[test]
    fn lists_are_shared_and_limited() {
        let mut m = Marks::default();
        let acute = m.add(0, 0x301);
        assert_eq!((m.add(0, 0x301), m.get(acute)), (acute, &[0x301][..]));
        let both = m.add(acute, 0x323);
        assert_eq!((m.get(both), m.get(0)), (&[0x301, 0x323][..], &[][..]));
        let many = (0..100).fold(0, |id, _| m.add(id, 0x301));
        assert_eq!(m.get(many), [0x301; MARKS_MAX]);
    }

    #[test]
    fn unused_lists_make_room() {
        let mut m = Marks::default();
        let first = m.add(0, 1);
        let mut n = 2;
        while !m.full() {
            m.add(0, n);
            n += 1;
        }
        assert_eq!(m.add(0, n), 0, "no room");
        m.keep([first].into_iter());
        assert!(!m.full());
        let new = m.add(0, n);
        assert_eq!((m.get(first), m.get(new)), (&[1][..], &[n][..]));
        // With every list in use, it does not ask again for each new one.
        while !m.full() {
            m.add(0, n);
            n += 1;
        }
        m.keep(0..=u16::MAX);
        assert!(!m.full());
        assert_eq!(m.add(0, n), 0);
    }

    /// The text of row `v` of the whole view, with its marks.
    fn row(t: &Term, v: usize) -> String {
        let mut out = String::new();
        t.vrow(v).unwrap().cells.iter().for_each(|c| t.push_text(&mut out, c));
        out.trim_end().into()
    }

    /// All text of the view, as a copy gives it.
    fn copied(t: &Term) -> String {
        let last = t.sb_base_abs + t.total_vrows() as u64 - 1;
        t.extract_clean_span(t.sb_base_abs, last, 0, None, None).unwrap().trim_end().into()
    }

    fn marked_cells(t: &Term) -> usize {
        (0..t.total_vrows()).flat_map(|v| t.vrow(v).unwrap().cells).filter(|c| c.comb != 0).count()
    }

    #[test]
    fn plain_rows_get_no_marks_from_rows_that_left_the_scrollback() {
        let mut t = Term::new(53, 12);
        t.feed("e\u{301}\r\n".repeat(SB_CAP + 500).as_bytes());
        assert_eq!(t.sb_count(), SB_CAP);
        assert_eq!(marked_cells(&t), SB_CAP + 11);
        t.feed("e\r\n\r\n".repeat(SB_CAP).as_bytes());
        assert_eq!(marked_cells(&t), 0);
        assert!((0..t.total_vrows()).all(|v| matches!(row(&t, v).as_str(), "" | "e")));
    }

    /// Every row has a list of its own. Three tables full of them go by, and the rows that left
    /// the scrollback make room in time: no row that is still there lost a mark.
    #[test]
    fn rows_that_left_the_scrollback_free_their_lists() {
        let mut t = Term::new(53, 12);
        // Four marks out of 16 give 65536 different lists.
        let line = |n: usize| {
            let mark = |i: usize| char::from_u32(0x300 + (n >> (4 * i) & 15) as u32).unwrap();
            format!("e{}", (0..4).map(mark).collect::<String>())
        };
        // Each line needs a list for every one of its prefixes.
        let lines = 3 * LISTS_MAX;
        for n in 0..lines {
            t.feed(format!("{}\r\n", line(n)).as_bytes());
        }
        let rows = t.total_vrows() - 1;
        for v in 0..rows {
            assert_eq!(row(&t, v), line(lines - rows + v), "row {v} of {rows}");
        }
        assert!(t.marks.lists.len() <= LISTS_MAX);
        // Without the rows, all of it is free again.
        t.feed(b"\x1b[3J\x1b[2J");
        t.marks.keep(std::iter::empty());
        assert_eq!((t.marks.ids.len(), t.marks.free.len()), (0, t.marks.lists.len()));
    }

    #[test]
    fn the_two_screens_do_not_share_marks() {
        let mut t = Term::new(53, 12);
        t.feed("e\u{301}\x1b[?1049h\x1b[Ha".as_bytes());
        assert_eq!((row(&t, 0).as_str(), t.grid[0][0].comb), ("a", 0));
        t.feed("\x1b[2;1Ho\u{308}".as_bytes());
        assert_eq!(row(&t, 1), "o\u{308}");
        // The table fills up with marks of the alternate screen, which throws unused lists away.
        // Those of the main screen are in use.
        for n in 0..2 * LISTS_MAX as u32 {
            let marks =
                [0x300 + n % 64, 0x300 + n / 64 % 64, 0x1AB0 + n / 4096].map(char::from_u32);
            t.feed(
                format!("\x1b[3;1Hx{}", marks.map(Option::unwrap).iter().collect::<String>())
                    .as_bytes(),
            );
        }
        assert_eq!(row(&t, 1), "o\u{308}");
        t.feed(b"\x1b[?1049l");
        assert_eq!(
            (row(&t, 0).as_str(), row(&t, 1).as_str(), t.grid[1][0].comb),
            ("e\u{301}", "", 0)
        );
        assert_eq!(marked_cells(&t), 1);
    }

    /// 53, 80 and 45 columns are the fonts of the terminal. In each width one of the three
    /// kinds of cluster is at the end of a row or the start of the next one.
    #[test]
    fn marks_stay_on_their_characters_when_lines_wrap_again() {
        // One column each: Latin, an emoji with U+FE0F, and two Thai clusters.
        let clusters = ["e\u{301}", "❤\u{fe0f}", "ที่", "นี้", "x"];
        for shift in 0..clusters.len() {
            let text: Vec<&str> = clusters.iter().cycle().skip(shift).take(190).copied().collect();
            let mut t = Term::new(53, 12);
            t.feed(text.concat().as_bytes());
            for cols in [53, 80, 45, 53] {
                t.resize(cols, 12);
                for (n, want) in text.iter().enumerate() {
                    let cell = &t.vrow(n / cols).unwrap().cells[n % cols];
                    let mut got = String::new();
                    t.push_text(&mut got, cell);
                    assert_eq!(got, *want, "character {n} at {cols} columns");
                }
                assert_eq!(copied(&t), text.concat(), "{cols} columns");
                assert_eq!(marked_cells(&t), text.iter().filter(|c| **c != "x").count());
            }
        }
    }

    /// Erasing takes the marks away, and moving takes them along. Rows 1 to 5 of the screen
    /// have a character with a mark of its own in each column, and the cursor is on `c` in row 3.
    #[test]
    fn marks_go_where_their_cells_go() {
        const MARKS: [char; 5] = ['\u{301}', '\u{308}', '\u{323}', '\u{327}', '\u{303}'];
        let line = |r: usize, cols: &[usize]| -> String {
            cols.iter()
                .map(|&c| match c {
                    9 => " ".to_string(),
                    _ => format!("{}{}", ["a", "b", "c", "d", "e"][c], MARKS[(r + c) % 5]),
                })
                .collect::<String>()
                .trim_end()
                .into()
        };
        let all = [0, 1, 2, 3, 4];
        let none: [usize; 0] = [];
        /// What a row has after it: an old row, and which of its columns are left.
        type Left<'a> = (usize, &'a [usize]);
        let in_row: [(&str, &[usize]); 9] = [
            ("\x1b[K", &[0, 1]),
            ("\x1b[1K", &[9, 9, 9, 3, 4]),
            ("\x1b[2K", &none),
            ("\x1b[2X", &[0, 1, 9, 9, 4]),
            ("\x1b[2P", &[0, 1, 4]),
            ("\x1b[2@", &[0, 1, 9, 9, 2]),
            ("\x1b[4h \x1b[4l", &[0, 1, 9, 2, 3]),
            (" ", &[0, 1, 9, 3, 4]),
            ("\x1b[99@", &[0, 1]),
        ];
        let rows: [(&str, [Left; 5]); 6] = [
            ("\x1b[J", [(0, &all), (1, &all), (2, &[0, 1]), (3, &none), (4, &none)]),
            ("\x1b[1J", [(0, &none), (1, &none), (2, &[9, 9, 9, 3, 4]), (3, &all), (4, &all)]),
            ("\x1b[2J", [(0, &none), (1, &none), (2, &none), (3, &none), (4, &none)]),
            ("\x1b[2L", [(0, &all), (1, &all), (2, &none), (2, &none), (2, &all)]),
            ("\x1b[2M", [(0, &all), (1, &all), (4, &all), (2, &none), (2, &none)]),
            ("\x1b[2S", [(2, &all), (3, &all), (4, &all), (2, &none), (2, &none)]),
        ];
        let mut cases: Vec<(&str, Vec<Left>)> =
            rows.iter().map(|(op, rows)| (*op, rows.to_vec())).collect();
        for (op, cols) in in_row {
            cases.push((op, (0..5).map(|r| (r, if r == 2 { cols } else { &all[..] })).collect()));
        }
        for (op, want) in cases {
            for screen in ["", "\x1b[?1049h\x1b[H"] {
                let mut t = Term::new(5, 5);
                let text: Vec<String> = (0..5).map(|r| line(r, &all)).collect();
                t.feed(format!("{screen}{}\x1b[3;3H{op}", text.join("\r\n")).as_bytes());
                let top = t.total_vrows() - 5;
                for (r, (from, cols)) in want.iter().enumerate() {
                    assert_eq!(row(&t, top + r), line(*from, cols), "row {r} after {op:?}");
                }
                // No blank cell keeps a mark that `row` would not show.
                let blank = t.grid[..5].iter().flatten().filter(|c| c.ch == ' ' as u32);
                assert!(blank.into_iter().all(|c| c.comb == 0), "{op:?}");
            }
        }
    }
}
