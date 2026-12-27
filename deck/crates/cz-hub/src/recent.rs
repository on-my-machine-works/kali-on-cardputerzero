//! A snapshot stays stable while the user chooses a value, even if another app writes.
use crate::{Hub, Target};

pub const PAGE: usize = 6;

pub struct Recent {
    items: Vec<Target>,
    filters: Vec<&'static str>,
    filter: usize,
    selected: usize,
}

impl Default for Recent {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl Recent {
    pub fn open() -> Self {
        Self::new(Hub::open().read().recent_targets)
    }

    fn new(mut items: Vec<Target>) -> Self {
        // Never feed Enter, escape sequences or other control bytes to the PTY.
        items.retain(|t| !t.value.is_empty() && !t.value.chars().any(char::is_control));
        let mut filters = vec!["all"];
        for item in &items {
            let name = item.kind.wire_name();
            if !filters.contains(&name) {
                filters.push(name);
            }
        }
        Self {
            items,
            filters,
            filter: 0,
            selected: 0,
        }
    }

    pub fn filter(&self) -> &'static str {
        self.filters[self.filter]
    }

    fn filtered(&self) -> impl Iterator<Item = &Target> {
        self.items
            .iter()
            .filter(|t| self.filter == 0 || t.kind.wire_name() == self.filter())
    }

    pub fn cycle(&mut self, step: isize) {
        self.filter =
            (self.filter as isize + step).rem_euclid(self.filters.len() as isize) as usize;
        self.selected = 0;
    }

    pub fn move_by(&mut self, step: isize) {
        let last = self.filtered().count().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(step).min(last);
    }

    pub fn rows(&self) -> impl Iterator<Item = &Target> {
        self.filtered().skip(self.selected / PAGE * PAGE).take(PAGE)
    }

    pub fn index(&self) -> usize {
        self.selected % PAGE
    }

    pub fn value(&self) -> Option<&str> {
        self.filtered().nth(self.selected).map(|t| t.value.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;

    #[test]
    fn picks_single_lines_and_pages_without_submitting() {
        let mut items = vec![
            Target::new(Kind::Text, "line\rnext", "test", ""),
            Target::new(Kind::Text, "\x1b[A", "test", ""),
            Target::new(Kind::Uri, "https://example.org/", "test", ""),
        ];
        items.extend((0..PAGE).map(|i| Target::new(Kind::Text, i.to_string(), "test", "")));
        let mut recent = Recent::new(items);
        assert_eq!(recent.value(), Some("https://example.org/"));
        recent.move_by(isize::MIN);
        assert_eq!(recent.index(), 0);
        recent.move_by(isize::MAX);
        assert_eq!(recent.rows().count(), 1);
        assert_eq!(recent.index(), 0);
        recent.cycle(-1);
        assert_eq!(recent.filter(), "text");
        assert_eq!(recent.value(), Some("0"));
        assert_eq!(Recent::new(Vec::new()).value(), None);
    }
}
