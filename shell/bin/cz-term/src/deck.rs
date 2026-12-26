//! DECK review mode: scrolling back through output, jumping between OSC 133
//! commands, the 2D pan view, and exporting output (with colours) for `ov`.

use crate::prefs::{calc_geom, Prefs};
use crate::term::{
    trimmed_len, Cell, CmdBlock, CmdState, Term, ATTR_BOLD, ATTR_DIM, ATTR_INVIS, ATTR_ITALIC,
    ATTR_OVERLINE, ATTR_REV, ATTR_SPACER, ATTR_STRIKE, ATTR_ULINE, CSPEC_DEF_BG, CSPEC_DEF_FG,
    MAX_COLS, MAX_ROWS, SB_CAP,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Live,
    Deck,
    Help,
}

/// Quick Help's tabs, in the order of their soft keys: the first is the one it opens on.
pub const HELP_KEYS: usize = 0;
pub const HELP_OV: usize = 1;
pub const HELP_TOGGLES: usize = 2;
pub const HELP_TABS: usize = 3;
/// Quick Help's soft keys: `Close`, a key for each tab, then the export to `ov`.
pub const HELP_SOFTKEYS: [&str; 5] = ["Close", "TermKey", "ov Keys", "Toggles", "->OV All"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelpKey {
    Close,
    Tab(usize),
    ExportAll,
}

/// What Quick Help's soft key `slot` does, as [`HELP_SOFTKEYS`] labels it.
pub fn help_softkey(slot: usize) -> HelpKey {
    match slot {
        0 => HelpKey::Close,
        1..=HELP_TABS => HelpKey::Tab(slot - 1),
        _ => HelpKey::ExportAll,
    }
}

#[derive(Clone, Debug)]
pub struct Deck {
    pub mode: Mode,
    pub prev_mode: Mode,
    /// Rows above the bottom; 0 is the live end.
    pub scroll_off: usize,
    /// 2D pan over whole logical lines instead of wrapped rows.
    pub unwrap: bool,
    pub pan_x: usize,
    /// The `id` of a command, or None to follow the scroll position. Not its place in the list,
    /// which changes when old commands drop out.
    pub focused: Option<i32>,
    /// [`HELP_KEYS`], [`HELP_OV`] or [`HELP_TOGGLES`].
    pub help_tab: usize,
    pub help_sel: usize,
    pub battery: Option<u8>,
    pub charging: bool,
    pub clock: String,
    /// Chawan is the program in front: the soft keys drive it, and its screen
    /// keeps the bottom bar.
    pub browser: bool,
    /// The session on the screen, from 1, and how many there are.
    pub session: (usize, usize),
}

impl Default for Deck {
    fn default() -> Self {
        Deck {
            mode: Mode::Live,
            prev_mode: Mode::Live,
            scroll_off: 0,
            unwrap: false,
            pan_x: 0,
            focused: None,
            help_tab: HELP_KEYS,
            help_sel: 0,
            battery: None,
            charging: false,
            clock: String::new(),
            browser: false,
            session: (1, 1),
        }
    }
}

/// The most cells one logical line can hold (16 screen widths), and the most rows it
/// is rebuilt from.
pub const LINE_CAP: usize = MAX_COLS * 16;
const LINE_ROWS: usize = 32;

/// One logical line, joined from rows that wrapped into each other.
pub struct LogicalLine {
    pub cells: Vec<Cell>,
    pub marks: u8,
    pub cmd_id: i16,
    /// The row after this line.
    pub next: usize,
}

pub fn logical_line(t: &Term, start: usize) -> LogicalLine {
    let total = t.total_vrows();
    let mut cells = Vec::new();
    let mut marks = 0u8;
    let mut cmd_id: i16 = -1;
    let mut v = start;
    while v < total {
        let Some(row) = t.vrow(v) else { break };
        marks |= row.marks;
        if cmd_id <= 0 && row.cmd_id > 0 {
            cmd_id = row.cmd_id;
        }
        for c in &row.cells[..row.text_len(None)] {
            if cells.len() < LINE_CAP {
                cells.push(*c);
            }
        }
        v += 1;
        if !row.wrapped || v - start >= LINE_ROWS {
            break;
        }
    }
    LogicalLine { cells, marks, cmd_id, next: v }
}

impl Deck {
    /// Show Quick Help on `tab`, over the mode to go back to.
    pub fn open_help(&mut self, tab: usize) {
        self.prev_mode = self.mode;
        self.mode = Mode::Help;
        self.help_tab = tab;
    }

    pub fn deck_geom_rows(prefs: &Prefs) -> usize {
        calc_geom(prefs.font, true, true).rows
    }

    pub fn clamp(&mut self, t: &Term, prefs: &Prefs) {
        let max_off = t.total_vrows().saturating_sub(Self::deck_geom_rows(prefs));
        self.scroll_off = self.scroll_off.min(max_off);
        self.pan_x = self.pan_x.min(MAX_COLS * 15);
    }

    pub fn scroll_by(&mut self, t: &Term, prefs: &Prefs, delta: isize) {
        self.scroll_off = self.scroll_off.saturating_add_signed(delta);
        self.clamp(t, prefs);
    }

    pub fn pan_by(&mut self, t: &Term, prefs: &Prefs, delta: isize) {
        self.pan_x = self.pan_x.saturating_add_signed(delta);
        self.clamp(t, prefs);
    }

    /// While scrolled back, new output must not move the view. `saved` is what `rows_saved`
    /// gave before it. The length of the scrollback does not grow any more when it is full.
    pub fn follow_output(&mut self, t: &Term, prefs: &Prefs, saved: u64) {
        self.focused = self.focused_at(t).map(|at| t.cmds[at].id);
        if self.scroll_off == 0 || t.in_alt {
            return;
        }
        self.scroll_off += t.rows_saved().saturating_sub(saved) as usize;
        // ED 3 and RIS make the scrollback shorter.
        self.clamp(t, prefs);
    }

    /// Resizes the grid. The view stays on the command that it jumped to, or else the row below
    /// it stays there, as in VTE. `prefs` has the new layout.
    pub fn resize(&mut self, t: &mut Term, prefs: &Prefs, (cols, rows): (usize, usize)) {
        let mut below = t.sb_base_abs + t.total_vrows().saturating_sub(self.scroll_off) as u64;
        if !t.resize_with(cols, rows, &mut below) || t.in_alt || self.scroll_off == 0 {
            return;
        }
        let below = below.saturating_sub(t.sb_base_abs) as usize;
        self.scroll_off = t.total_vrows().saturating_sub(below);
        match self.focused_at(t) {
            Some(at) => self.scroll_to_cmd(t, prefs, at),
            None => self.clamp(t, prefs),
        }
    }

    fn top_abs(&self, t: &Term, rows: usize) -> u64 {
        let top_v = t.total_vrows().saturating_sub(rows).saturating_sub(self.scroll_off);
        t.sb_base_abs + top_v as u64
    }

    /// Where the focused command is in the list. The oldest ones drop out of the scrollback and
    /// the newest ones go when the screen is erased, so without it one of the ends is nearest.
    fn focused_at(&self, t: &Term) -> Option<usize> {
        let id = self.focused?;
        let last = t.cmds.len().checked_sub(1)?;
        let nearest = if t.cmds[last].id < id { last } else { 0 };
        Some(t.cmds.iter().position(|b| b.id == id).unwrap_or(nearest))
    }

    /// The command the view is on: the focused one, else the last one whose prompt is
    /// at or above the top row, else the last finished one.
    pub fn focused_cmd<'a>(&self, t: &'a Term) -> Option<&'a CmdBlock> {
        if t.cmds.is_empty() {
            return None;
        }
        if let Some(i) = self.focused_at(t) {
            return t.cmds.get(i);
        }
        if self.scroll_off == 0 {
            return t.cmds.iter().rev().find(|b| b.has_output);
        }
        let top_abs = self.top_abs(t, t.rows);
        t.cmds.iter().rev().find(|b| b.prompt_abs <= top_abs + 1).or_else(|| t.latest_finished())
    }

    fn scroll_to_cmd(&mut self, t: &Term, prefs: &Prefs, idx: usize) {
        let Some(b) = t.cmds.get(idx) else { return };
        let rows = Self::deck_geom_rows(prefs) as i64;
        let target_v = (b.prompt_abs.max(t.sb_base_abs) - t.sb_base_abs) as i64;
        self.scroll_off = (t.total_vrows() as i64 - rows - target_v).max(0) as usize;
        self.focused = Some(b.id);
        self.clamp(t, prefs);
    }

    /// Moves to the previous (`dir` < 0) or next command with output. Without any
    /// commands it scrolls half a page.
    pub fn jump_cmd(&mut self, t: &Term, prefs: &Prefs, dir: isize) {
        let rows = Self::deck_geom_rows(prefs);
        if t.cmds.is_empty() {
            let step = (rows / 2 + 1) as isize;
            self.scroll_by(t, prefs, if dir < 0 { step } else { -step });
            return;
        }
        let n = t.cmds.len();
        let cur = match self.focused_at(t) {
            Some(i) => i as isize,
            None if self.scroll_off == 0 => n as isize,
            None => {
                let top_abs = self.top_abs(t, rows);
                t.cmds
                    .iter()
                    .rposition(|b| b.prompt_abs <= top_abs)
                    .map_or(n as isize, |i| i as isize)
            }
        };
        let mut idx = cur + dir;
        while idx >= 0 && (idx as usize) < n {
            let b = &t.cmds[idx as usize];
            if b.has_output || idx == 0 {
                self.scroll_to_cmd(t, prefs, idx as usize);
                return;
            }
            idx += dir;
        }
        if dir > 0 {
            self.focused = None;
            self.scroll_off = 0;
        } else {
            self.scroll_to_cmd(t, prefs, 0);
        }
    }

    pub fn go_top(&mut self, t: &Term, prefs: &Prefs) {
        self.focused = None;
        self.scroll_off = SB_CAP + MAX_ROWS;
        self.clamp(t, prefs);
    }
}

fn push_utf8(out: &mut Vec<u8>, cp: u32) {
    let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
    let mut b = [0u8; 4];
    out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
}

fn sgr_for(fg: u16, bg: u16, attr: u16) -> String {
    let mut s = String::from("\x1b[0");
    for (bit, code) in [
        (ATTR_BOLD, ";1"),
        (ATTR_DIM, ";2"),
        (ATTR_ITALIC, ";3"),
        (ATTR_ULINE, ";4"),
        (ATTR_REV, ";7"),
        (ATTR_INVIS, ";8"),
        (ATTR_STRIKE, ";9"),
        (ATTR_OVERLINE, ";53"),
    ] {
        if attr & bit != 0 {
            s.push_str(code);
        }
    }
    let rgb = |c: u16| {
        let ch = |v: u16| (v & 0x1F) as u32 * 255 / 31;
        (ch(c >> 10), ch(c >> 5), ch(c))
    };
    for (spec, base, bright, ext) in [(fg, 30, 90, 38), (bg, 40, 100, 48)] {
        if spec & 0xFF00 == 0x0100 {
            let idx = (spec & 0xFF) as u32;
            if idx < 8 {
                s.push_str(&format!(";{}", base + idx));
            } else if idx < 16 {
                s.push_str(&format!(";{}", bright + idx - 8));
            } else {
                s.push_str(&format!(";{ext};5;{idx}"));
            }
        } else if spec & 0x8000 != 0 {
            let (r, g, b) = rgb(spec);
            s.push_str(&format!(";{ext};2;{r};{g};{b}"));
        }
    }
    s.push('m');
    s
}

/// Rows `v_start..=v_end` as UTF-8 with SGR colours, one logical line per line.
pub fn export_rows(t: &Term, v_start: usize, v_end: usize) -> Option<(Vec<u8>, usize)> {
    let total = t.total_vrows();
    if total == 0 {
        return None;
    }
    let mut v_end = v_end.min(total - 1);
    if v_start > v_end {
        return None;
    }
    while v_end > v_start {
        match t.vrow(v_end) {
            Some(r) if r.wrapped || trimmed_len(r.cells, r.cells.len()) > 0 => break,
            _ => v_end -= 1,
        }
    }
    let mut out = Vec::new();
    let mut lines = 0;
    let mut v = v_start;
    while v <= v_end {
        let line = logical_line(t, v);
        v = line.next.max(v + 1);
        let (mut fg, mut bg, mut attr) = (CSPEC_DEF_FG, CSPEC_DEF_BG, 0u16);
        for c in line.cells.iter().filter(|c| c.attr & ATTR_SPACER == 0) {
            if c.fg != fg || c.bg != bg || c.attr != attr {
                fg = c.fg;
                bg = c.bg;
                attr = c.attr;
                out.extend_from_slice(sgr_for(fg, bg, attr).as_bytes());
            }
            push_utf8(&mut out, if c.ch == 0 { b' ' as u32 } else { c.ch });
            t.marks.get(c.comb).iter().for_each(|&m| push_utf8(&mut out, m));
        }
        if fg != CSPEC_DEF_FG || bg != CSPEC_DEF_BG || attr != 0 {
            out.extend_from_slice(b"\x1b[0m");
        }
        out.push(b'\n');
        lines += 1;
    }
    if out.is_empty() {
        out.extend_from_slice(b"(empty command output)\n");
    }
    Some((out, lines))
}

/// The output to open in `ov` and its caption: all scrollback, or the focused command
/// in DECK, or the last finished command (or the last one with output) in LIVE.
pub fn export_cmd_or_all(t: &Term, deck: &Deck, all: bool) -> Option<(Vec<u8>, String)> {
    let total = t.total_vrows();
    let whole = || {
        export_rows(t, 0, total.saturating_sub(1))
            .map(|(buf, lines)| (buf, format!("[Scrollback {lines}L]")))
    };
    if all {
        return whole();
    }
    let blk = if deck.mode == Mode::Deck { deck.focused_cmd(t) } else { t.latest_finished() }
        .or_else(|| t.cmds.iter().rev().find(|b| b.has_output));
    if let Some(b) = blk.filter(|b| b.has_output) {
        let a0 = b.output_abs.max(t.sb_base_abs);
        let mut a1 =
            if b.state == CmdState::Done { b.end_abs } else { t.sb_base_abs + total as u64 - 1 };
        if a1 < a0 {
            a1 = a0;
        }
        let cap = if b.state == CmdState::Done {
            format!(
                "[#{} exit:{}] {}",
                b.id,
                b.exit_code,
                if b.preview.is_empty() { "cmd" } else { &b.preview }
            )
        } else {
            format!("[#{} live] {}", b.id, if b.preview.is_empty() { "cmd" } else { &b.preview })
        };
        let v0 = (a0 - t.sb_base_abs) as usize;
        let v1 = (a1 - t.sb_base_abs) as usize;
        return export_rows(t, v0, v1).map(|(buf, _)| (buf, cap));
    }
    whole()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::Font;
    use crate::term::CMD_CAP;

    fn session() -> Term {
        let mut t = Term::new(20, 5);
        for i in 0..20 {
            t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07cmd{i}\r\n\x1b]133;C\x07").as_bytes());
            t.feed(format!("\x1b[31mout{i}\x1b[0m\r\n\x1b]133;D;{}\x07", i % 2).as_bytes());
        }
        t.feed(b"\x1b]133;A\x07$ ");
        t
    }

    #[test]
    fn exports_the_last_command_with_colours() {
        let t = session();
        let (buf, cap) = export_cmd_or_all(&t, &Deck::default(), false).unwrap();
        assert_eq!(cap, "[#20 exit:1] cmd19");
        assert_eq!(String::from_utf8(buf).unwrap(), "\x1b[0;31mout19\x1b[0m\n");
    }

    /// The row below the view.
    fn seen(t: &Term, d: &Deck) -> String {
        let row = t.vrow(t.total_vrows() - d.scroll_off).unwrap();
        row.cells.iter().map(|c| char::from_u32(c.ch).unwrap()).collect::<String>().trim().into()
    }

    #[test]
    fn new_output_does_not_move_the_view() {
        let prefs = Prefs::defaults(Font::Pf12, false);
        for before in [100, SB_CAP + 100] {
            let mut t = Term::new(53, 13);
            t.feed((0..before).map(|n| format!("line {n}\r\n")).collect::<String>().as_bytes());
            let mut d = Deck { mode: Mode::Deck, scroll_off: 40, ..Deck::default() };
            let view = seen(&t, &d);
            for _ in 0..10 {
                let saved = t.rows_saved();
                t.feed(b"more\r\nand more\r\n");
                d.follow_output(&t, &prefs, saved);
                assert_eq!(seen(&t, &d), view);
            }
            // Erasing the scrollback saves nothing.
            let saved = t.rows_saved();
            t.feed(b"\x1b[3J");
            assert_eq!(t.rows_saved(), saved);
            d.follow_output(&t, &prefs, saved);
            assert_eq!(d.scroll_off, t.total_vrows() - Deck::deck_geom_rows(&prefs));
        }
    }

    #[test]
    fn a_resize_keeps_the_view_on_its_text() {
        let mut t = Term::new(53, 13);
        for n in 0..SB_CAP {
            let text = format!("\x1b]133;A\x07{n:04}\r\n\x1b]133;C\x07{}\r\n", "x".repeat(n % 90));
            t.feed(text.as_bytes());
        }
        let mut d = Deck { mode: Mode::Deck, ..Deck::default() };
        d.scroll_off = (30..)
            .find(|&off| seen(&t, &Deck { scroll_off: off, ..d.clone() }).starts_with("20"))
            .unwrap();
        let view = seen(&t, &d);
        let sizes = [
            (Font::Pf15, (45, 11)),
            (Font::Dense, (80, 24)),
            (Font::Pf12, (53, 13)),
            (Font::Pf12, (53, 14)),
        ];
        for (font, size) in sizes {
            let prefs = Prefs::defaults(font, false);
            d.resize(&mut t, &prefs, size);
            assert_eq!(((t.cols, t.rows), seen(&t, &d)), (size, view.clone()));
        }
        // After a jump, the prompt stays the first row.
        d.jump_cmd(&t, &Prefs::defaults(Font::Pf12, false), -1);
        let id = d.focused.unwrap();
        for (font, size) in sizes {
            let prefs = Prefs::defaults(font, false);
            d.resize(&mut t, &prefs, size);
            let first = d.top_abs(&t, Deck::deck_geom_rows(&prefs));
            let prompt = t.cmd_by_id(id).unwrap().prompt_abs;
            assert_eq!((d.focused, first), (Some(id), prompt), "{size:?}");
        }
    }

    /// Runs the commands `from..to`, whose output is their number. The view follows each write.
    fn run(t: &mut Term, d: &mut Deck, prefs: &Prefs, numbers: std::ops::Range<usize>) {
        for n in numbers {
            let saved = t.rows_saved();
            t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07run {n}\r\n\x1b]133;C\x07").as_bytes());
            t.feed(format!("{n}\r\n\x1b]133;D;0\x07").as_bytes());
            d.follow_output(t, prefs, saved);
        }
    }

    fn focus(d: &Deck, t: &Term) -> String {
        d.focused_cmd(t).map_or(String::new(), |b| b.preview.clone())
    }

    /// The list holds `CMD_CAP` commands. When old ones drop out, the focus and the view stay on
    /// the same command, and all that acts on the focus finds it.
    #[test]
    fn the_focus_stays_on_its_command_when_old_ones_drop_out() {
        let prefs = Prefs::defaults(Font::Pf12, false);
        let (mut t, mut d) = (Term::new(53, 12), Deck::default());
        run(&mut t, &mut d, &prefs, 0..CMD_CAP);
        d.mode = Mode::Deck;
        for _ in 0..10 {
            d.jump_cmd(&t, &prefs, -1);
        }
        let want = format!("run {}", CMD_CAP - 10);
        assert_eq!(focus(&d, &t), want);
        for n in 0..CMD_CAP - 10 {
            run(&mut t, &mut d, &prefs, CMD_CAP + n..CMD_CAP + n + 1);
            assert_eq!((t.cmds.len(), focus(&d, &t)), (CMD_CAP, want.clone()));
            let rows = Deck::deck_geom_rows(&prefs);
            assert_eq!(d.top_abs(&t, rows), d.focused_cmd(&t).unwrap().prompt_abs);
        }
        let (out, _) = export_cmd_or_all(&t, &d, false).unwrap();
        assert_eq!(out, format!("{}\n", CMD_CAP - 10).as_bytes());
        // It is the oldest one now, and the next one is its neighbour still.
        assert_eq!(t.cmds[0].preview, want);
        d.jump_cmd(&t, &prefs, 1);
        assert_eq!(focus(&d, &t), format!("run {}", CMD_CAP - 9));
    }

    /// The focused command itself drops out: the focus goes to the oldest one left.
    #[test]
    fn the_focus_moves_to_the_oldest_command_when_its_own_drops_out() {
        let prefs = Prefs::defaults(Font::Pf12, false);
        let (mut t, mut d) = (Term::new(53, 12), Deck::default());
        run(&mut t, &mut d, &prefs, 0..CMD_CAP);
        d.mode = Mode::Deck;
        for _ in 0..CMD_CAP + 3 {
            d.jump_cmd(&t, &prefs, -1);
        }
        assert_eq!(focus(&d, &t), "run 0");
        for n in 1..=5 {
            run(&mut t, &mut d, &prefs, CMD_CAP + n - 1..CMD_CAP + n);
            assert_eq!((focus(&d, &t), d.focused), (format!("run {n}"), Some(t.cmds[0].id)));
        }
        // Many at once, without a look at the list in between.
        let saved = t.rows_saved();
        run(&mut t, &mut Deck::default(), &prefs, 0..CMD_CAP);
        assert_eq!(focus(&d, &t), "run 0");
        d.follow_output(&t, &prefs, saved);
        assert_eq!(d.focused, Some(t.cmds[0].id));
        d.jump_cmd(&t, &prefs, 1);
        assert_eq!(focus(&d, &t), "run 1");
    }

    /// RIS and ED 3 take the rows and RIS the commands away under the view. Every key still works,
    /// before and after the main loop has looked at the new output.
    #[test]
    fn the_deck_works_after_ris_and_ed3() {
        let prefs = Prefs::defaults(Font::Pf12, false);
        for clear in ["\x1bc", "\x1b[3J", "\x1b[?1049h\x1bc", "\x1bc\x1b]133;A\x07$ "] {
            for follow in [false, true] {
                let (mut t, mut d) = (Term::new(53, 12), Deck::default());
                run(&mut t, &mut d, &prefs, 0..CMD_CAP + 5);
                d.mode = Mode::Deck;
                for _ in 0..20 {
                    d.jump_cmd(&t, &prefs, -1);
                }
                assert!(d.focused.is_some() && d.scroll_off > 0);
                let saved = t.rows_saved();
                t.feed(clear.as_bytes());
                if follow {
                    d.follow_output(&t, &prefs, saved);
                    let max = t.total_vrows() - Deck::deck_geom_rows(&prefs);
                    assert!(d.scroll_off <= max, "{clear:?}: {}", d.scroll_off);
                }
                if clear.ends_with('c') {
                    assert_eq!(focus(&d, &t), "", "{clear:?}");
                    assert!(!follow || d.focused.is_none(), "{clear:?}");
                }
                for dir in [-1, -1, 1, 1, 1, -1] {
                    d.focused_cmd(&t);
                    export_cmd_or_all(&t, &d, false);
                    d.jump_cmd(&t, &prefs, dir);
                    d.scroll_by(&t, &prefs, dir * 3);
                }
                d.go_top(&t, &prefs);
                d.resize(&mut t, &prefs, (45, 11));
                d.jump_cmd(&t, &prefs, 1);
                run(&mut t, &mut d, &prefs, 900..903);
                d.scroll_off = 0;
                d.focused = None;
                d.jump_cmd(&t, &prefs, -1);
                assert_eq!(focus(&d, &t), "run 902", "{clear:?}");
            }
        }
    }

    /// What `->OV` shows for the last command, without the colours.
    fn last_output(t: &Term) -> String {
        String::from_utf8(export_cmd_or_all(t, &Deck::default(), false).unwrap().0).unwrap()
    }

    /// `clear` as terminfo, BusyBox and other programs send it. What comes after it is the
    /// output of the command, in `->OV` and in DECK, wherever the command began.
    #[test]
    fn the_output_after_clear_is_whole() {
        let prefs = Prefs::defaults(Font::Pf12, false);
        let clears = [
            "\x1b[H\x1b[2J\x1b[3J",
            "\x1b[3J\x1b[H\x1b[2J",
            "\x1b[H\x1b[J",
            "\x1b[2J\x1b[H",
            "\x1b[H\x1b[J\x1b[3J",
        ];
        for clear in clears {
            for (before, count) in [(0, 5), (4, 15), (9, 5), (9, 40), (60, 5), (60, 40)] {
                let (mut t, mut d) = (Term::new(53, 12), Deck::default());
                run(&mut t, &mut d, &prefs, 0..3);
                t.completed_cmds.clear();
                t.feed("x\r\n".repeat(before).as_bytes());
                t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07clear; seq\r\n\x1b]133;C\x07before\r\n");
                t.feed(clear.as_bytes());
                let want: String = (1..=count).map(|n| format!("{n}\n")).collect();
                t.feed(want.replace('\n', "\r\n").as_bytes());
                // While it runs, DECK is on it; `->OV` takes the last finished one.
                d.mode = Mode::Deck;
                let (out, _) = export_cmd_or_all(&t, &d, false).unwrap();
                assert_eq!(out, want.as_bytes(), "{clear:?} {before} live");
                t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
                assert_eq!(last_output(&t), want, "{clear:?} {before}");
                // DECK jumps to its first line, and no older command shows its text.
                d.jump_cmd(&t, &prefs, -1);
                assert_eq!(focus(&d, &t), "clear; seq");
                let (out, _) = export_cmd_or_all(&t, &d, false).unwrap();
                assert_eq!(out, want.as_bytes());
                if count == 40 {
                    let rows = Deck::deck_geom_rows(&prefs);
                    let v = (d.top_abs(&t, rows) - t.sb_base_abs) as usize;
                    assert_eq!(t.vrow(v).unwrap().cells[0].ch, '1' as u32);
                }
                let at = t.cmds.iter().position(|b| b.preview == "clear; seq").unwrap();
                for b in t.cmds.range(..at) {
                    let kept = t.sb_base_abs..t.cmds[at].output_abs;
                    assert!(kept.contains(&b.end_abs), "{clear:?} {before}: {b:?}");
                }
            }
        }
    }

    /// The focus goes to the nearest command when the screen is erased under it.
    #[test]
    fn the_focus_survives_an_erased_screen() {
        let prefs = Prefs::defaults(Font::Pf12, false);
        let (mut t, mut d) = (Term::new(53, 12), Deck::default());
        run(&mut t, &mut d, &prefs, 0..20);
        t.completed_cmds.clear();
        d.mode = Mode::Deck;
        d.jump_cmd(&t, &prefs, -1);
        assert_eq!(focus(&d, &t), "run 19");
        t.feed(b"\x1b[H\x1b[2J");
        let last = t.cmds.back().unwrap().preview.clone();
        assert!(last != "run 19" && last != "run 0");
        assert_eq!(focus(&d, &t), last);
        t.feed(b"\x1b[3J");
        assert!(t.cmds.is_empty() && focus(&d, &t).is_empty());
        d.jump_cmd(&t, &prefs, -1);
    }

    #[test]
    fn exports_combining_marks() {
        let mut t = Term::new(20, 3);
        t.feed("e\u{301} 中\u{323}x".as_bytes());
        let (buf, _) = export_rows(&t, 0, 0).unwrap();
        assert_eq!(
            crate::save::strip_ansi(std::str::from_utf8(&buf).unwrap()),
            "e\u{301} 中\u{323}x\n"
        );
    }

    #[test]
    fn jumps_between_commands() {
        let t = session();
        let prefs = Prefs::defaults(Font::Pf12, false);
        let mut d = Deck { mode: Mode::Deck, ..Deck::default() };
        d.jump_cmd(&t, &prefs, -1);
        let first = d.focused;
        assert!(first.is_some());
        d.jump_cmd(&t, &prefs, -1);
        assert!(d.focused < first);
        d.go_top(&t, &prefs);
        assert_eq!(d.scroll_off, t.total_vrows() - Deck::deck_geom_rows(&prefs));
    }

    #[test]
    fn wrapped_lines_in_the_scrollback_join_without_gaps() {
        let mut t = Term::new(10, 3);
        let line: String = (0..35).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
        t.feed(line.as_bytes());
        t.feed(b"\r\nx\r\ny\r\nz");
        assert!(t.sb_count() >= 4, "the whole line is in the scrollback");
        let l = logical_line(&t, 0);
        let s: String = l.cells.iter().map(|c| char::from_u32(c.ch).unwrap()).collect();
        assert_eq!(s, line);
        let (buf, _) = export_rows(&t, 0, 3).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), format!("{line}\n"));
    }

    #[test]
    fn logical_lines_join_wrapped_rows() {
        let mut t = Term::new(4, 3);
        t.feed(b"abcdefgh\r\nxy");
        let l = logical_line(&t, 0);
        let s: String = l.cells.iter().map(|c| char::from_u32(c.ch).unwrap()).collect();
        assert_eq!((s.as_str(), l.next), ("abcdefgh", 2));
    }
}
