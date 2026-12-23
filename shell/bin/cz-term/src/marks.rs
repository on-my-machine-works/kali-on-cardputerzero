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
}
