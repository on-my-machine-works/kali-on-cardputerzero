//! The managed block, and the lines of the user around it.

use super::Line;

const BEGIN: &str = "# BEGIN CZ-MANAGED";
const END: &str = "# END CZ-MANAGED";
const BOARD_NOTE: &str = "# CardputerZero V0.3 (set by cz-board)";
const UART: &str = "enable_uart";
const CORE_MIN: &str = "core_freq_min";
/// What releases without the block wrote.
const OLD_CORE_MIN: &str = "core_freq_min=150";
const OLD_UART_NOTES: [&str; 2] = [
    "# CardputerZero Cap UART",
    "# CardputerZero Cap GNSS/LoRa UART",
];
pub const ALL: &str = "all";

/// `[NAME]` at the start of a line.
fn section_of(line: &Line) -> Option<String> {
    let (name, _) = line.text.trim().strip_prefix('[')?.split_once(']')?;
    Some(name.trim().to_lowercase())
}

fn applies(section: &str) -> bool {
    matches!(section, ALL | "cm0")
}

/// Each line, and if it counts on this board. `section` is the filter above the first one.
pub fn with_filter<'a>(
    lines: &'a [Line],
    section: &str,
) -> impl Iterator<Item = (&'a Line, bool)> + 'a {
    let mut on = applies(section);
    lines.iter().map(move |line| {
        if let Some(section) = section_of(line) {
            on = applies(&section);
        }
        (line, on)
    })
}

fn last_section(lines: &[Line]) -> Option<String> {
    lines.iter().rev().find_map(section_of)
}

fn value_of<'a>(line: &'a Line, key: &str) -> Option<&'a str> {
    let rest = line.text.trim_start().strip_prefix(key)?;
    let value = rest.trim_start().strip_prefix('=')?;
    Some(value.split_whitespace().next().unwrap_or_default())
}

fn uart_in(line: &Line) -> Option<bool> {
    value_of(line, UART).map(|value| value == "1")
}

pub fn uart_of<'a>(lines: impl Iterator<Item = (&'a Line, bool)>) -> Option<bool> {
    let ours = lines.filter(|(_, on)| *on);
    ours.filter_map(|(line, _)| uart_in(line)).last()
}

fn board_overlay(line: &Line) -> Option<&str> {
    let name = line.text.strip_prefix("dtoverlay=")?;
    matches!(name, "cz-v3-keys" | "cz-v3-board" | "cz-v3-headphones").then_some(name)
}

fn is_our_note(line: &Line) -> bool {
    let is_old = |note| {
        let rest = line.text.strip_prefix(note);
        rest.is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    };
    line.text == BOARD_NOTE || OLD_UART_NOTES.into_iter().any(is_old)
}

#[derive(Clone, Copy, PartialEq)]
enum Take {
    All,
    /// Only what an old release wrote.
    Old,
    None,
}

#[derive(Default)]
pub struct Config {
    is_whole: bool,
    /// The block is not under the filter of another board.
    is_in_effect: bool,
    has_header: bool,
    pub uart: Option<bool>,
    core_min: Option<String>,
    overlays: Vec<String>,
    before: Vec<Line>,
    /// Lines in the block that are not ours.
    other: Vec<Line>,
    after: Vec<Line>,
}

impl Config {
    pub fn parse(lines: &[Line]) -> Config {
        let mut config = Config::default();
        let is_mark = |line: &&Line| line.text == BEGIN || line.text == END;
        let marks: Vec<_> = lines
            .iter()
            .filter(is_mark)
            .map(|l| l.text.as_str())
            .collect();
        if marks == [BEGIN, END] {
            config.read_block(lines);
        } else {
            config.collect(lines);
        }
        config
    }

    fn read_block(&mut self, lines: &[Line]) {
        let mut parts = lines.split(|line| line.text == BEGIN || line.text == END);
        let mut part = || parts.next().unwrap_or_default();
        let (before, block, after) = (part(), part(), part());
        self.is_whole = true;
        self.before = before.into();
        self.after = after.into();
        for line in block {
            let is_header = line.text.trim().eq_ignore_ascii_case("[all]");
            if is_header && self.other.is_empty() && !self.has_header {
                self.has_header = true;
            } else if !self.take(line, Take::All) {
                self.other.push(line.clone());
            }
        }
        let above = last_section(&self.before);
        self.is_in_effect = self.has_header || above.is_none_or(|section| applies(&section));
        if !self.is_in_effect {
            // Only the block moves.
            self.before.append(&mut self.other);
            self.before.append(&mut self.after);
        }
    }

    /// There is no block yet, or it is damaged.
    fn collect(&mut self, lines: &[Line]) {
        for (line, on) in with_filter(lines, ALL) {
            let take = if on { Take::Old } else { Take::None };
            if line.text != BEGIN && line.text != END && !self.take(line, take) {
                self.before.push(line.clone());
            }
        }
        if self.uart == Some(true) {
            self.core_min = None;
        }
    }

    /// `false` when the line belongs to the user.
    fn take(&mut self, line: &Line, take: Take) -> bool {
        let is_old_uart = matches!(line.text.as_str(), "enable_uart=0" | "enable_uart=1");
        if let Some(name) = board_overlay(line) {
            self.overlays.push(name.into());
        } else if take == Take::All && uart_in(line).is_some() || take == Take::Old && is_old_uart {
            self.uart = uart_in(line);
        } else if take == Take::All && value_of(line, CORE_MIN).is_some()
            || take == Take::Old && line.text == OLD_CORE_MIN
        {
            self.core_min = Some(line.text.trim().into());
        } else {
            return is_our_note(line);
        }
        true
    }

    pub fn is_in_order(&self) -> bool {
        self.is_whole && self.is_in_effect
    }

    /// The filter at the end of the block.
    fn section_after(&self) -> String {
        let inside = last_section(&self.other).or(self.has_header.then(|| ALL.into()));
        let section = inside.or_else(|| last_section(&self.before));
        section.unwrap_or_else(|| ALL.into())
    }

    fn user_lines(&self) -> impl Iterator<Item = (&Line, bool)> {
        with_filter(&self.before, ALL).chain(with_filter(&self.after, &self.section_after()))
    }

    pub fn user_uart(&self) -> Option<bool> {
        uart_of(self.user_lines())
    }

    pub fn set_uart(&mut self, on: bool) {
        self.uart = Some(on);
        // Without the UART, the core clock may go down when idle.
        if self
            .core_min
            .as_deref()
            .is_none_or(|own| own == OLD_CORE_MIN)
        {
            let is_core_min = |(line, on)| on && value_of(line, CORE_MIN).is_some();
            let has_own = self.user_lines().any(is_core_min);
            self.core_min = (!on && !has_own).then(|| OLD_CORE_MIN.into());
        }
    }

    pub fn drop_user_uart(&mut self) {
        let kept = |lines: &[Line], section: &str| -> Vec<Line> {
            let all = with_filter(lines, section);
            let kept = all.filter(|(line, on)| !(*on && uart_in(line).is_some()));
            kept.map(|(line, _)| line.clone()).collect()
        };
        let after = kept(&self.after, &self.section_after());
        self.before = kept(&self.before, ALL);
        self.after = after;
    }

    /// `false` when no overlay of the board is there that these could change.
    pub fn set_board(&mut self, overlays: &str) -> bool {
        self.overlays = overlays.split_whitespace().map(String::from).collect();
        if self.overlays.is_empty() {
            return true;
        }
        let mut has_base = false;
        for line in self.before.iter_mut().chain(&mut self.after) {
            // M5Stack's own V0.3 overlays send key codes that no app here knows.
            let retail = match line.text.as_str() {
                "dtoverlay=cardputerzero-v3-overlay" => "dtoverlay=cardputerzero-v5-overlay",
                "dtoverlay=bq27220_v3" => "dtoverlay=bq27220_v5",
                "dtoverlay=cardputerzero-v5-overlay" | "dtoverlay=bq27220_v5" => {
                    has_base = true;
                    continue;
                }
                _ => continue,
            };
            *line = Line::new(retail);
            has_base = true;
        }
        has_base
    }

    pub fn render(&self) -> Vec<Line> {
        let mut out = self.before.clone();
        let mut has_header = self.has_header;
        if !self.is_in_effect {
            while out.last().is_some_and(Line::is_blank) {
                out.pop();
            }
            has_header = last_section(&out).is_some_and(|section| !applies(&section));
            if !out.is_empty() {
                out.push(Line::new(""));
            }
        }
        let mut add = |text: &str| out.push(Line::new(text));
        add(BEGIN);
        if has_header {
            add("[all]");
        }
        if let Some(on) = self.uart {
            add(&format!("{UART}={}", u8::from(on)));
        }
        if let Some(core_min) = &self.core_min {
            add(core_min);
        }
        if !self.overlays.is_empty() {
            add(BOARD_NOTE);
        }
        for name in &self.overlays {
            add(&format!("dtoverlay={name}"));
        }
        out.extend_from_slice(&self.other);
        out.push(Line::new(END));
        out.extend_from_slice(&self.after);
        out
    }
}
