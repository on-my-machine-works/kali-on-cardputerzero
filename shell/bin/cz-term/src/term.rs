//! The terminal: screen grid, alternate screen, scrollback, OSC 133 command blocks,
//! and the byte parser. Nothing here touches the screen or the PTY; replies the
//! program asks for (cursor position, device attributes) are queued in `replies`.

use std::collections::VecDeque;

use crate::gfx::{self, Gfx, Tile};
use crate::marks::Marks;
use crate::reflow::{Place, Wrapper};
use crate::sixel::Sixel;

pub const MAX_COLS: usize = 80;
pub const MAX_ROWS: usize = 24;
pub const SB_CAP: usize = 2048;
pub const CMD_CAP: usize = 64;

/// Colour of a cell, packed in 16 bits: default background, default foreground, a
/// palette index (`0x01nn`), or 24-bit colour kept as RGB555 (`0x8000`).
pub const CSPEC_DEF_BG: u16 = 0x0000;
pub const CSPEC_DEF_FG: u16 = 0x0001;

pub const fn cspec_idx(i: u8) -> u16 {
    0x0100 | i as u16
}

pub const fn cspec_rgb(r: u8, g: u8, b: u8) -> u16 {
    0x8000 | ((r as u16 >> 3) << 10) | ((g as u16 >> 3) << 5) | (b as u16 >> 3)
}

pub const ATTR_BOLD: u16 = 1 << 0;
pub const ATTR_REV: u16 = 1 << 1;
/// Any underline. The style bits below pick double, curly or dotted; none is single.
pub const ATTR_ULINE: u16 = 1 << 2;
pub const ATTR_DIM: u16 = 1 << 3;
pub const ATTR_ITALIC: u16 = 1 << 4;
pub const ATTR_STRIKE: u16 = 1 << 5;
pub const ATTR_OVERLINE: u16 = 1 << 6;
pub const ATTR_INVIS: u16 = 1 << 7;
pub const ATTR_ULINE_DOUBLE: u16 = 1 << 8;
pub const ATTR_ULINE_CURLY: u16 = 1 << 9;
pub const ATTR_ULINE_DOTTED: u16 = 1 << 10;
/// The left half of a double-width character; the next cell is its spacer.
pub const ATTR_WIDE: u16 = 1 << 11;
/// The right half of a double-width character: a blank the left half draws over.
pub const ATTR_SPACER: u16 = 1 << 12;
const ULINE_ALL: u16 = ATTR_ULINE | ATTR_ULINE_DOUBLE | ATTR_ULINE_CURLY | ATTR_ULINE_DOTTED;

pub const MARK_PROMPT: u8 = 1;
pub const MARK_INPUT: u8 = 2;
pub const MARK_OUTPUT: u8 = 4;
pub const MARK_DONE: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: u32,
    pub fg: u16,
    pub bg: u16,
    pub attr: u16,
    /// The zero-width characters after `ch` (a list in `Term::marks`), 0, or `PADDING`.
    pub comb: u16,
    /// The sixel tile drawn over the cell (an id in `Gfx::tiles`), or 0.
    pub img: u32,
}

/// In `Cell::comb` of a blank last column: the wide character that comes next did not fit, so
/// the column is not text when the row goes on in the next one. A space that was printed there
/// is.
pub const PADDING: u16 = u16::MAX;

impl Cell {
    pub const BLANK: Cell =
        Cell { ch: b' ' as u32, fg: CSPEC_DEF_FG, bg: CSPEC_DEF_BG, attr: 0, comb: 0, img: 0 };

    /// Makes a half of a wide character that lost the other one a space. It keeps its colours
    /// and style, as in xterm (`ScrnWriteText`) and VTE (`cleanup_fragments`).
    fn blank_half(&mut self) {
        self.ch = b' ' as u32;
        self.attr &= !(ATTR_WIDE | ATTR_SPACER);
        self.comb = 0;
    }
}

/// Six sessions with a full scrollback have a million cells.
const _: () = assert!(std::mem::size_of::<Cell>() == 16);

pub type Row = [Cell; MAX_COLS];

/// A row that scrolled off the top of the main screen.
#[derive(Clone)]
pub struct SbRow {
    pub cells: Row,
    /// The terminal's width when the row scrolled off: a wrapped row is full up to
    /// it, and the cells after it are not part of the line.
    pub cols: u8,
    pub wrapped: bool,
    pub marks: u8,
    pub cmd_id: i16,
}

impl SbRow {
    fn view(&self) -> VRow<'_> {
        VRow {
            cells: &self.cells[..usize::from(self.cols)],
            wrapped: self.wrapped,
            marks: self.marks,
            cmd_id: self.cmd_id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdState {
    Prompt,
    Running,
    Done,
}

/// One shell command, as OSC 133 marked it. Rows are absolute: they count every row
/// that ever entered the scrollback, so they stay valid while old rows drop out.
#[derive(Clone, Debug)]
pub struct CmdBlock {
    pub id: i32,
    pub prompt_abs: u64,
    pub input_abs: u64,
    pub output_abs: u64,
    pub end_abs: u64,
    pub input_col: usize,
    pub has_output: bool,
    pub state: CmdState,
    pub exit_code: i32,
    pub preview: String,
    pub cwd: Option<std::path::PathBuf>,
    /// An OSC 133 D on the same row as the last text. A following prompt
    /// may already have overwritten the rest of that row when we save it.
    pub end_col: Option<usize>,
    /// When OSC 133 C came in.
    pub started_at: Option<std::time::Instant>,
    /// From OSC 133 C to D.
    pub duration_ms: Option<u64>,
    /// Read at OSC 133 C, before long output scrolls it away.
    pub command_text: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    /// After `ESC` and this intermediate byte, up to the final byte. 0 when there were
    /// more: no such sequence is known.
    EscInter(u8),
    Csi,
    /// A CSI longer than `CSI_MAX`, up to its final byte. Part of one must not run.
    CsiIgnore,
    Osc,
    OscEsc,
    /// After `ESC P`: the DCS parameters, up to the byte that names the string.
    DcsEntry,
    /// Inside a DCS, SOS, PM or APC string, up to its ST; `str_kind` says what it
    /// is for.
    Str,
    StrEsc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StrKind {
    Skip,
    /// `DCS + q`: XTGETTCAP, a terminfo capability query.
    Tcap,
    /// APC: kitty graphics commands start with `G`.
    Apc,
    /// `DCS q`: a sixel picture.
    Sixel,
}

/// What DECSC saves and DECRC restores.
#[derive(Clone, Copy)]
struct SavedCursor {
    cx: usize,
    cy: usize,
    wrap_pending: bool,
    fg: u16,
    bg: u16,
    attr: u16,
    g0_acs: bool,
    g1_acs: bool,
    shift_out: bool,
    origin: bool,
}

impl SavedCursor {
    /// What DECRC gives when nothing is saved.
    const HOME: SavedCursor = SavedCursor {
        cx: 0,
        cy: 0,
        wrap_pending: false,
        fg: CSPEC_DEF_FG,
        bg: CSPEC_DEF_BG,
        attr: 0,
        g0_acs: false,
        g1_acs: false,
        shift_out: false,
        origin: false,
    };
}

/// Colours a program can ask for with OSC 4, 10, 11 and 12, as 8-bit RGB.
#[derive(Clone)]
pub struct Colors {
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub cursor: [u8; 3],
    pub ansi: [[u8; 3]; PALETTE],
}

/// Colours in the xterm palette, and sixel colour registers.
pub const PALETTE: usize = 256; // not-a-panel-dimension

/// A tab stop in every eighth column, one bit for each.
const DEFAULT_TABS: u128 = u128::MAX / 0xFF; // 0x0101…01
const _: () = assert!(MAX_COLS <= u128::BITS as usize);

const CSI_MAX: usize = 256; // not-a-panel-dimension
const DCS_HEAD_MAX: usize = 32;
const TCAP_MAX: usize = 512;
/// A long OSC 8 link or a path fits. A longer OSC is dropped whole.
const OSC_MAX: usize = 4096;
const TITLE_MAX: usize = 47;
const PREVIEW_MAX: usize = 35;

pub struct Term {
    pub grid: Box<[Row; MAX_ROWS]>,
    alt_grid: Box<[Row; MAX_ROWS]>,
    pub row_wrapped: [bool; MAX_ROWS],
    /// `row_wrapped` of the main screen, while the alternate one shows.
    main_wrapped: [bool; MAX_ROWS],
    pub row_marks: [u8; MAX_ROWS],
    pub row_cmd_id: [i16; MAX_ROWS],
    /// An OSC 133 mark came with a wrap pending, so its row gets the mark when it begins.
    late_mark: bool,

    sb: VecDeque<SbRow>,
    /// Absolute number of the oldest row still in the scrollback.
    pub sb_base_abs: u64,

    pub cmds: VecDeque<CmdBlock>,
    /// Commands that finished and are not logged yet.
    pub completed_cmds: Vec<i32>,
    next_cmd_id: i32,
    active_cmd_id: i32,

    pub cols: usize,
    pub rows: usize,
    pub cx: usize,
    pub cy: usize,
    /// The saved cursors of the main and the alternate screen.
    saved: [SavedCursor; 2],
    /// The size of the main screen's rows in `alt_grid`, while the alternate one shows.
    main_size: (usize, usize),
    scroll_top: usize,
    scroll_bot: usize,
    cur_fg: u16,
    cur_bg: u16,
    cur_attr: u16,
    pub cursor_vis: bool,
    pub app_cursor: bool,
    /// Mode 2004: the program wants a paste between `CSI 200 ~` and `CSI 201 ~`.
    pub bracketed_paste: bool,
    autowrap: bool,
    /// Tab stops, bit 0 for the first column. A resize keeps them, and new columns have the
    /// default ones.
    tabs: u128,
    /// IRM: a new character moves the rest of the row to the right.
    insert: bool,
    /// Mode 45: BS and CUB go back over a soft wrap.
    reverse_wrap: bool,
    /// DECOM: rows count from the top margin, and the cursor stays inside the margins.
    origin: bool,
    wrap_pending: bool,
    pub in_alt: bool,
    /// Set when the program enters or leaves the alternate screen; the caller resizes
    /// the PTY (alternate-screen apps can use the whole LCD) and clears it.
    pub alt_changed: bool,
    /// Grid sizes (columns, rows) for the main and the alternate screen. The grid
    /// takes the new size as soon as the screen changes, because programs often ask
    /// for the size in the same write.
    pub screen_sizes: Option<[(usize, usize); 2]>,
    /// The character set of G0 and of G1: DEC Special Graphics, or ASCII.
    g0_acs: bool,
    g1_acs: bool,
    /// After SO, text uses G1.
    shift_out: bool,

    state: State,
    csi: Vec<u8>,
    osc: Vec<u8>,
    /// The OSC is longer than `OSC_MAX`. Part of one must not run.
    osc_overflowed: bool,
    /// OSC ended with BEL, so the reply ends with BEL too.
    osc_bel: bool,
    pub title: String,
    /// The character that REP repeats, or 0 when something else came after it.
    last_cp: u32,
    utf8_cp: u32,
    utf8_rem: u8,
    /// The range of the next byte. The second one can have a smaller range, which leaves out
    /// overlong forms, surrogates and what is past U+10FFFF.
    utf8_next: (u8, u8),
    dcs_head: Vec<u8>,
    str_kind: StrKind,
    str_buf: Vec<u8>,

    /// Pixel size of a cell, for the size reports (`CSI 14 t`, `CSI 16 t`).
    pub cell: (usize, usize),
    /// The theme's colours, for OSC 4/10/11/12 queries.
    pub colors: Box<Colors>,
    /// Images and where they are placed.
    pub gfx: Gfx,
    /// The combining marks that the cells name.
    pub marks: Marks,
    sixel: Option<Box<Sixel>>,

    /// Bytes to write back to the program, such as a cursor position report.
    pub replies: Vec<u8>,
}

impl Term {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.clamp(1, MAX_COLS);
        let rows = rows.clamp(1, MAX_ROWS);
        Term {
            grid: Box::new([[Cell::BLANK; MAX_COLS]; MAX_ROWS]),
            alt_grid: Box::new([[Cell::BLANK; MAX_COLS]; MAX_ROWS]),
            row_wrapped: [false; MAX_ROWS],
            main_wrapped: [false; MAX_ROWS],
            row_marks: [0; MAX_ROWS],
            row_cmd_id: [-1; MAX_ROWS],
            late_mark: false,
            sb: VecDeque::new(),
            sb_base_abs: 0,
            cmds: VecDeque::new(),
            completed_cmds: Vec::new(),
            next_cmd_id: 1,
            active_cmd_id: -1,
            cols,
            rows,
            cx: 0,
            cy: 0,
            saved: [SavedCursor::HOME; 2],
            main_size: (cols, rows),
            scroll_top: 0,
            scroll_bot: rows - 1,
            cur_fg: CSPEC_DEF_FG,
            cur_bg: CSPEC_DEF_BG,
            cur_attr: 0,
            cursor_vis: true,
            app_cursor: false,
            bracketed_paste: false,
            autowrap: true,
            tabs: DEFAULT_TABS,
            insert: false,
            reverse_wrap: false,
            origin: false,
            wrap_pending: false,
            in_alt: false,
            alt_changed: false,
            screen_sizes: None,
            g0_acs: false,
            g1_acs: false,
            shift_out: false,
            state: State::Ground,
            csi: Vec::with_capacity(CSI_MAX),
            osc: Vec::new(),
            osc_overflowed: false,
            osc_bel: false,
            title: String::new(),
            last_cp: 0,
            utf8_cp: 0,
            utf8_rem: 0,
            utf8_next: (0x80, 0xBF),
            dcs_head: Vec::new(),
            str_kind: StrKind::Skip,
            str_buf: Vec::new(),
            cell: (6, 12),
            colors: Box::new(crate::theme::Theme::KaliDark.colors()),
            gfx: Gfx::default(),
            marks: Marks::default(),
            sixel: None,
            replies: Vec::new(),
        }
    }

    fn blank(&self) -> Cell {
        Cell { fg: self.cur_fg, bg: self.cur_bg, ..Cell::BLANK }
    }

    pub fn sb_count(&self) -> usize {
        self.sb.len()
    }

    /// The rows that ever went into the scrollback, also those that dropped out of it.
    pub fn rows_saved(&self) -> u64 {
        self.cur_abs_row(0)
    }

    fn cur_abs_row(&self, grid_r: usize) -> u64 {
        self.sb_base_abs + self.sb.len() as u64 + grid_r as u64
    }

    /// The image placement row of grid row 0: absolute on the main screen, 0 on the
    /// alternate screen.
    pub fn screen_top(&self) -> i64 {
        if self.in_alt {
            0
        } else {
            self.cur_abs_row(0) as i64
        }
    }

    pub fn has_visible_content(&self) -> bool {
        if self.in_alt || !self.sb.is_empty() {
            return true;
        }
        (0..self.rows).any(|r| trimmed_len(&self.grid[r], self.cols) > 0)
    }

    fn sb_push_grid_row(&mut self, r: usize) {
        if self.in_alt || r >= MAX_ROWS {
            return;
        }
        if self.sb.len() >= SB_CAP {
            self.sb.pop_front();
            self.sb_base_abs += 1;
            if !self.gfx.main.is_empty() {
                self.gfx.prune(self.sb_base_abs as i64, self.cell);
            }
        }
        self.sb.push_back(self.row_to_save(r));
    }

    /// Row `r` of the main screen, as the scrollback has it.
    fn row_to_save(&self, r: usize) -> SbRow {
        SbRow {
            cells: self.grid[r],
            cols: self.cols as u8,
            wrapped: self.row_wrapped[r],
            marks: self.row_marks[r],
            cmd_id: self.row_cmd_id[r],
        }
    }

    /// Rows of the whole view: the scrollback then the screen, or only the screen on
    /// the alternate screen.
    pub fn total_vrows(&self) -> usize {
        if self.in_alt {
            self.rows
        } else {
            self.sb.len() + self.rows
        }
    }

    /// One row of the whole view, with the number of columns it holds.
    pub fn vrow(&self, v: usize) -> Option<VRow<'_>> {
        if !self.in_alt && v < self.sb.len() {
            return Some(self.sb[v].view());
        }
        let gr = if self.in_alt { v } else { v - self.sb.len() };
        if gr >= self.rows {
            return None;
        }
        Some(VRow {
            cells: &self.grid[gr][..self.cols],
            wrapped: !self.in_alt && self.row_wrapped[gr],
            marks: if self.in_alt { 0 } else { self.row_marks[gr] },
            cmd_id: if self.in_alt { -1 } else { self.row_cmd_id[gr] },
        })
    }

    pub fn cmd_by_id(&self, id: i32) -> Option<&CmdBlock> {
        if id <= 0 {
            return None;
        }
        self.cmds.iter().find(|b| b.id == id)
    }

    fn cmd_by_id_mut(&mut self, id: i32) -> Option<&mut CmdBlock> {
        if id <= 0 {
            return None;
        }
        self.cmds.iter_mut().find(|b| b.id == id)
    }

    pub fn latest_finished(&self) -> Option<&CmdBlock> {
        self.cmds.iter().rev().find(|b| b.has_output && b.state == CmdState::Done)
    }

    fn clear_region(&mut self, r0: usize, c0: usize, r1: usize, c1: usize) {
        let bl = self.blank();
        for r in r0..=r1 {
            if r >= self.rows {
                continue;
            }
            let sc = if r == r0 { c0 } else { 0 };
            let ec = if r == r1 { c1 } else { self.cols - 1 };
            let ec = ec.min(self.cols - 1);
            self.split_wide(r, sc);
            self.split_wide(r, ec + 1);
            for cell in self.grid[r].iter_mut().take(ec + 1).skip(sc) {
                *cell = bl;
            }
            if ec >= self.cols - 1 {
                // Without its end, the row does not go on in the next one.
                self.row_wrapped[r] = false;
                if sc == 0 && !self.in_alt {
                    self.row_marks[r] = 0;
                    self.row_cmd_id[r] = self.active_cmd_id as i16;
                }
            }
        }
    }

    /// Sets if the row above row `r` goes on in it. Above the first one that is the newest
    /// scrollback row, but the alternate screen has none.
    fn set_wrap_above(&mut self, r: usize, wrapped: bool) {
        if r > 0 {
            self.row_wrapped[r - 1] = wrapped;
        } else if let Some(row) = self.sb.back_mut().filter(|_| !self.in_alt) {
            row.wrapped = wrapped;
        }
    }

    fn blank_row(&mut self, r: usize) {
        let bl = self.blank();
        self.grid[r] = [bl; MAX_COLS];
        self.row_wrapped[r] = false;
        if !self.in_alt {
            self.row_marks[r] = 0;
            self.row_cmd_id[r] = self.active_cmd_id as i16;
        }
    }

    fn copy_row(&mut self, from: usize, to: usize) {
        self.grid[to] = self.grid[from];
        self.row_wrapped[to] = self.row_wrapped[from];
        if !self.in_alt {
            self.row_marks[to] = self.row_marks[from];
            self.row_cmd_id[to] = self.row_cmd_id[from];
        }
    }

    fn scroll_up(&mut self, top: usize, bot: usize, n: usize) {
        let bot = bot.min(self.rows - 1);
        if n == 0 || top > bot {
            return;
        }
        let n = n.min(bot - top + 1);
        if !self.in_alt && top == 0 {
            // Rows go to the scrollback and keep their absolute numbers, and so do
            // the images on them. With a footer below too, as in xterm and VTE, which
            // both do this for LF, SU and DL.
            let footer = self.cur_abs_row(bot + 1);
            for i in 0..n {
                self.sb_push_grid_row(i);
            }
            if bot + 1 < self.rows {
                self.renumber_footer(footer, n as u64);
            }
        } else if !self.gfx.placements(self.in_alt).is_empty() {
            let t0 = self.screen_top();
            self.gfx.scroll(self.in_alt, t0 + top as i64, t0 + bot as i64, -(n as i64), self.cell);
        }
        // n <= bot - top + 1, so bot + 1 - n >= top: no underflow.
        for r in top..bot + 1 - n {
            self.copy_row(r + n, r);
        }
        for r in bot + 1 - n..=bot {
            self.blank_row(r);
        }
        // Where rows were cut out or came in, the row above goes on in one that has moved. VTE
        // does this with `set_hard_wrapped`.
        if top > 0 {
            self.set_wrap_above(top, false);
        }
        self.set_wrap_above(bot + 1 - n, false);
    }

    /// The rows from `from` on stayed on the screen while `n` rows above them were saved,
    /// so their absolute numbers grow.
    fn renumber_footer(&mut self, from: u64, n: u64) {
        for b in &mut self.cmds {
            // Output that starts below the command line starts on the row its line feed
            // makes, and not in the footer.
            let new_row = b.input_abs < from && b.output_abs == from;
            if !(new_row && b.end_abs == from) && b.end_abs >= from {
                b.end_abs += n;
            }
            if !new_row && b.output_abs >= from {
                b.output_abs += n;
            }
            // The same for an input that starts after a full row, below its prompt.
            if b.input_abs >= from && !(b.prompt_abs < from && b.input_abs == from) {
                b.input_abs += n;
            }
            if b.prompt_abs >= from {
                b.prompt_abs += n;
            }
        }
        self.gfx.shift_main(from as i64, n as i64);
    }

    /// The whole screen was erased, as `clear` does. The running command can go on above the row
    /// where it began, so its output starts at the top now. A finished command keeps only what
    /// it has in the scrollback. The alternate screen has no commands.
    fn commands_left_the_screen(&mut self) {
        if self.in_alt {
            return;
        }
        let top = self.cur_abs_row(0);
        self.drop_commands(|b| b.output_abs >= top);
        let mut mark = None;
        for b in &mut self.cmds {
            if b.state == CmdState::Done {
                if b.end_abs >= top {
                    (b.end_abs, b.end_col) = (top.saturating_sub(1), None);
                }
                continue;
            }
            b.prompt_abs = b.prompt_abs.min(top);
            if b.output_abs >= top {
                // The command line is gone, and `command_text` has what it was.
                (b.input_abs, b.output_abs, b.end_abs) = (top, top, top);
                b.input_col = 0;
                mark = Some(if b.has_output { MARK_OUTPUT } else { MARK_PROMPT });
            }
        }
        if let Some(mark) = mark {
            self.row_marks[0] |= mark;
            self.late_mark = false;
        }
    }

    /// The scrollback was erased, also from the alternate screen. Rows keep their numbers, so
    /// only what named an erased row changes.
    fn commands_left_the_scrollback(&mut self) {
        let first = self.sb_base_abs;
        self.drop_commands(|b| b.end_abs < first);
        for b in &mut self.cmds {
            b.prompt_abs = b.prompt_abs.max(first);
            if b.input_abs < first {
                b.output_abs = b.output_abs.max(first);
                b.end_abs = b.end_abs.max(first);
                (b.input_abs, b.input_col) = (b.output_abs, 0);
            }
        }
    }

    /// Drops the finished commands that `erased` picks, but not one that the session log has yet
    /// to see.
    fn drop_commands(&mut self, erased: impl Fn(&CmdBlock) -> bool) {
        let unseen = &self.completed_cmds;
        self.cmds.retain(|b| b.state != CmdState::Done || unseen.contains(&b.id) || !erased(b));
        if self.cmd_by_id(self.active_cmd_id).is_none() {
            self.active_cmd_id = -1;
        }
    }

    fn scroll_down(&mut self, top: usize, bot: usize, n: usize) {
        let bot = bot.min(self.rows - 1);
        if n == 0 || top > bot {
            return;
        }
        let n = n.min(bot - top + 1);
        if !self.gfx.placements(self.in_alt).is_empty() {
            let t0 = self.screen_top();
            self.gfx.scroll(self.in_alt, t0 + top as i64, t0 + bot as i64, n as i64, self.cell);
        }
        let mut r = bot;
        while r >= top + n {
            self.copy_row(r - n, r);
            r -= 1;
        }
        for r in top..top + n {
            self.blank_row(r);
        }
        self.set_wrap_above(top, false);
        self.row_wrapped[bot] = false;
    }

    /// DECSTR: the modes, the margins and the pen go back to their defaults. The text and the
    /// cursor stay. The VT510 turns autowrap off here; xterm and VTE turn it on.
    fn soft_reset(&mut self) {
        self.saved[self.in_alt as usize] = SavedCursor::HOME;
        self.cur_fg = CSPEC_DEF_FG;
        self.cur_bg = CSPEC_DEF_BG;
        self.cur_attr = 0;
        self.scroll_top = 0;
        self.scroll_bot = self.rows - 1;
        self.cursor_vis = true;
        self.app_cursor = false;
        self.bracketed_paste = false;
        self.autowrap = true;
        self.insert = false;
        self.reverse_wrap = false;
        self.origin = false;
        self.g0_acs = false;
        self.g1_acs = false;
        self.shift_out = false;
    }

    /// RIS: the state after power-up, on an empty normal screen. The scrollback goes too, as in
    /// xterm (`VTReset` with `saved`) and VTE, with all that names a row or a cell in it. The
    /// numbers of rows and commands go on, so an old one never names something new.
    fn full_reset(&mut self) {
        if self.in_alt {
            self.enter_alt(false, false);
        }
        self.soft_reset();
        self.saved = [SavedCursor::HOME; 2];
        self.tabs = DEFAULT_TABS;
        self.cx = 0;
        self.cy = 0;
        self.wrap_pending = false;
        self.sb_base_abs += self.sb.len() as u64;
        self.sb = VecDeque::new();
        self.cmds.clear();
        self.completed_cmds.clear();
        self.active_cmd_id = -1;
        for r in 0..MAX_ROWS {
            self.grid[r] = [Cell::BLANK; MAX_COLS];
            self.alt_grid[r] = [Cell::BLANK; MAX_COLS];
        }
        self.row_wrapped = [false; MAX_ROWS];
        self.main_wrapped = [false; MAX_ROWS];
        self.row_marks = [0; MAX_ROWS];
        self.row_cmd_id = [-1; MAX_ROWS];
        self.late_mark = false;
        self.marks = Marks::default();
        self.gfx.reset();
    }

    /// Changes the grid size. A new width wraps the lines of the main screen again. The
    /// alternate one is only cut, because its programs draw it again, and the main screen
    /// waits until it is back.
    ///
    /// Fewer rows: those above the cursor go into the scrollback until its line fits, and what
    /// is below that line and does not fit is lost, as in xterm and VTE. More rows: blank ones
    /// come in below, as in xterm and by default in kitty. VTE takes old ones back.
    pub fn resize(&mut self, cols: usize, rows: usize) -> bool {
        self.resize_with(cols, rows, &mut 0)
    }

    /// The same, and `view`, the absolute number of a row, follows the text of that row.
    pub fn resize_with(&mut self, cols: usize, rows: usize, view: &mut u64) -> bool {
        let cols = cols.clamp(1, MAX_COLS);
        let rows = rows.clamp(1, MAX_ROWS);
        if cols == self.cols && rows == self.rows {
            return false;
        }
        if cols == self.cols {
            self.change_rows(rows);
        } else if self.in_alt {
            self.cut_columns(cols);
            self.change_rows(rows);
        } else {
            self.reflow(cols, rows, view);
        }
        self.scroll_top = 0;
        self.scroll_bot = rows - 1;
        true
    }

    fn change_rows(&mut self, rows: usize) {
        let old = self.rows;
        if rows < old {
            let mut end = self.cy + 1;
            while end < old && self.row_wrapped[end - 1] {
                end += 1;
            }
            let shift = end.saturating_sub(rows).min(self.cy);
            self.scroll_up(0, old - 1, shift);
            self.cy -= shift;
            // The line can be longer than the screen.
            self.row_wrapped[rows - 1] = false;
        }
        for r in old..rows {
            self.grid[r] = [Cell::BLANK; MAX_COLS];
            self.row_wrapped[r] = false;
            // These two are the main screen's.
            if !self.in_alt {
                self.row_marks[r] = 0;
                self.row_cmd_id[r] = self.active_cmd_id as i16;
            }
        }
        self.rows = rows;
    }

    /// Wraps the lines of the main screen and its scrollback again. All that names a row moves
    /// with its text, but for the cursor that DECSC saved: it keeps its place on the screen.
    fn reflow(&mut self, cols: usize, rows: usize, view: &mut u64) {
        let (saved, base) = (self.sb.len(), self.sb_base_abs);
        // The blank rows at the end of the screen are not text.
        let blank = |c: &Cell| {
            (c.ch, c.bg, c.img) == (Cell::BLANK.ch, CSPEC_DEF_BG, 0)
                && matches!(c.comb, 0 | PADDING)
        };
        let used =
            |r: usize| self.row_marks[r] != 0 || !self.grid[r][..self.cols].iter().all(blank);
        let end = (self.cy + 1..self.rows).rfind(|&r| used(r)).unwrap_or(self.cy) + 1;
        let screen: Vec<SbRow> = (0..end).map(|r| self.row_to_save(r)).collect();
        let total = saved + end;
        let line_end = (self.cy + 1..end).find(|&r| !self.row_wrapped[r - 1]).unwrap_or(end);

        let cursor_col = self.cx + usize::from(self.wrap_pending);
        let cursor_row = saved + self.cy;
        // The text of a row, and if its line goes on in the next one. A blank before the cursor
        // counts as text, because it cannot be told from a space that was typed.
        let extent = |n: usize, row: &SbRow| {
            let goes_on = row.wrapped && n + 1 < total;
            let len = VRow { wrapped: goes_on, ..row.view() }.text_len(None);
            (if n == cursor_row { len.max(cursor_col) } else { len }, goes_on)
        };

        let old = |abs: u64| abs.saturating_sub(base) as usize;
        // A part of a command that waits for the pending wrap goes where the cursor goes.
        let waits = (self.wrap_pending && self.autowrap).then(|| self.next_place());
        let place = |abs: u64, col: usize| match waits {
            Some(next) if next == (abs, col) => Place { row: cursor_row, col: cursor_col },
            _ => Place { row: old(abs), col },
        };
        let mut cursor = Place { row: cursor_row, col: cursor_col };
        let mut top = Place { row: saved, col: 0 };
        let mut below = Place { row: saved + line_end, col: 0 };
        let mut seen = Place { row: old(*view), col: 0 };
        // The prompt, the input, the output and the last character of each command.
        let mut cmds: Vec<[Place; 4]> = Vec::with_capacity(self.cmds.len());
        for b in &mut self.cmds {
            let last = old(b.end_abs);
            if b.state == CmdState::Done && b.end_col.is_none() {
                // Another line can join the row, so name the end when the row goes on.
                let row = if last < saved { self.sb.get(last) } else { screen.get(last - saved) };
                let len = row.map(|row| extent(last, row)).filter(|(_, goes_on)| *goes_on);
                b.end_col = len.map(|(len, _)| len);
            }
            cmds.push([
                place(b.prompt_abs, 0),
                place(b.input_abs, b.input_col),
                place(b.output_abs, 0),
                Place { row: last, col: b.end_col.map_or(MAX_COLS, |c| c.saturating_sub(1)) },
            ]);
        }
        let images = self.gfx.main.iter();
        let mut images: Vec<Place> =
            images.map(|p| Place { row: old(p.row.max(0) as u64), col: p.col as usize }).collect();

        let mut places: Vec<&mut Place> = vec![&mut cursor, &mut top, &mut below, &mut seen];
        places.extend(cmds.iter_mut().flatten().chain(&mut images));
        places.sort_by_key(|p| (p.row, p.col));
        let mut wrapper = Wrapper::new(cols, &mut places);
        for (n, row) in self.sb.iter().chain(&screen).enumerate() {
            let (len, goes_on) = extent(n, row);
            wrapper.push::<true>(row, len, goes_on, |_, _| {});
        }
        wrapper.finish();

        // The first row stays the first one, or goes up until the line of the cursor fits.
        let top = below.row.saturating_sub(rows).min(cursor.row).max(top.row);
        let first = top.saturating_sub(SB_CAP);
        let new =
            |old_abs: u64, p: Place| if old_abs < base { old_abs } else { base + p.row as u64 };
        for (b, [mut prompt, mut input, mut output, last]) in self.cmds.iter_mut().zip(cmds) {
            if b.id == self.active_cmd_id && (waits.is_some() || b.state == CmdState::Prompt) {
                // With the wrap pending at the new width, it waits for the next row.
                for p in [&mut prompt, &mut input, &mut output] {
                    if (p.row, p.col) == (cursor.row, cols) {
                        *p = Place { row: p.row + 1, col: 0 };
                    }
                }
            }
            b.prompt_abs = new(b.prompt_abs, prompt);
            if b.input_abs >= base {
                b.input_col = input.col;
            }
            b.input_abs = new(b.input_abs, input);
            b.output_abs = new(b.output_abs, output);
            if b.end_abs >= base {
                b.end_col =
                    b.end_col.map(|c| if c == 0 { last.col } else { (last.col + 1).min(cols) });
            }
            b.end_abs = new(b.end_abs, last);
        }
        for (p, place) in self.gfx.main.iter_mut().zip(images) {
            if p.row >= base as i64 {
                p.row = (base + place.row as u64) as i64;
                p.col = place.col.min(cols - 1) as u32;
            }
        }
        *view = new(*view, seen);

        // Now for the rows. Each old one leaves the scrollback before its new ones come in.
        let room = (top - first).next_power_of_two().saturating_sub(saved);
        self.sb.reserve_exact(room);
        self.sb_base_abs = base + first as u64;
        (self.cols, self.rows) = (cols, rows);
        for r in 0..rows {
            self.grid[r] = [Cell::BLANK; MAX_COLS];
            self.row_wrapped[r] = false;
            self.row_marks[r] = 0;
            self.row_cmd_id[r] = self.active_cmd_id as i16;
        }
        let mut wrapper = Wrapper::new(cols, &mut []);
        for n in 0..total {
            let row = if n < saved { self.sb.pop_front() } else { screen.get(n - saved).cloned() };
            let Some(row) = row else { break };
            let (len, goes_on) = extent(n, &row);
            wrapper.push::<false>(&row, len, goes_on, |n, row| {
                if n >= top {
                    self.show_row(n - top, row);
                } else if n >= first {
                    if self.sb.len() == self.sb.capacity() {
                        // Not twice the size, as `push_back` would make it.
                        self.sb.reserve_exact(MAX_ROWS);
                    }
                    self.sb.push_back(row);
                }
            });
        }
        if first > 0 {
            self.gfx.prune(self.sb_base_abs as i64, self.cell);
        }
        self.cy = cursor.row - top;
        self.cx = cursor.col.min(cols - 1);
        self.wrap_pending = cursor.col == cols;
        if !self.wrap_pending {
            self.put_late_mark();
        }
    }

    /// Puts a new row on the screen, if it is on it.
    fn show_row(&mut self, r: usize, row: SbRow) {
        if r < self.rows {
            self.grid[r] = row.cells;
            self.row_wrapped[r] = row.wrapped && r + 1 < self.rows;
            self.row_marks[r] = row.marks;
            self.row_cmd_id[r] = row.cmd_id;
        }
    }

    /// Changes the width and leaves each row where it is. What a narrower screen cuts off is
    /// gone, and does not come back when it gets wider.
    fn cut_columns(&mut self, cols: usize) {
        let kept = cols.min(self.cols);
        for r in 0..self.rows {
            self.split_wide(r, kept);
            self.grid[r][kept..].fill(Cell::BLANK);
        }
        self.row_wrapped = [false; MAX_ROWS];
        if self.wrap_pending && cols > self.cols {
            // There is a column after the last character now.
            self.cx += 1;
        }
        self.cx = self.cx.min(cols - 1);
        self.wrap_pending = false;
        self.cols = cols;
    }

    /// Blanks the other half of a double-width character at (`r`, `c`), which is
    /// about to be overwritten.
    fn break_wide(&mut self, r: usize, c: usize) {
        let attr = self.grid[r][c].attr;
        if attr & ATTR_SPACER != 0 && c > 0 {
            self.grid[r][c - 1].blank_half();
        } else if attr & ATTR_WIDE != 0 && c + 1 < MAX_COLS {
            self.grid[r][c + 1].blank_half();
        }
    }

    /// Blanks a double-width character that has its halves on both sides of the left edge
    /// of column `c`, before the cells on one side are erased or moved.
    fn split_wide(&mut self, r: usize, c: usize) {
        if c > 0 && c < MAX_COLS && self.grid[r][c].attr & ATTR_SPACER != 0 {
            self.grid[r][c - 1..=c].iter_mut().for_each(Cell::blank_half);
        }
    }

    /// Moves the cells from the cursor on `n` columns to the right. The old text stays in the
    /// first `n` cells.
    fn shift_right(&mut self, n: usize) {
        let (cy, cx, cols) = (self.cy, self.cx, self.cols);
        self.split_wide(cy, cx);
        self.split_wide(cy, cols - n);
        self.grid[cy].copy_within(cx..cols - n, cx + n);
    }

    fn wrap_now(&mut self) {
        self.cx = 0;
        if self.cy == self.scroll_bot {
            self.scroll_up(self.scroll_top, self.scroll_bot, 1);
        } else if self.cy < self.rows - 1 {
            self.cy += 1;
        } else {
            // On the last row, below the region, there is no next row for the line to go on in.
            return;
        }
        self.set_wrap_above(self.cy, true);
        self.put_late_mark();
    }

    /// Where the next character goes: its absolute row, and its column. With a wrap pending that
    /// is the start of the next row, also when the row only comes in as the screen scrolls.
    fn next_place(&self) -> (u64, usize) {
        let row = self.cur_abs_row(self.cy);
        if !self.wrap_pending || !self.autowrap {
            return (row, self.cx);
        }
        // A region below the first row scrolls in place: the new row has the same number.
        let down =
            if self.cy == self.scroll_bot { self.scroll_top == 0 } else { self.cy + 1 < self.rows };
        (row + u64::from(down), 0)
    }

    /// Marks the row of the cursor if the part of a command that waited for it begins there.
    fn put_late_mark(&mut self) {
        if !self.late_mark || self.in_alt {
            return;
        }
        let (row, cy) = (self.cur_abs_row(self.cy), self.cy);
        let Some(b) = self.cmds.back().filter(|b| b.id == self.active_cmd_id) else { return };
        let (starts, mark) = match b.state {
            CmdState::Prompt if b.input_abs != b.prompt_abs => (b.input_abs, MARK_INPUT),
            CmdState::Prompt => (b.prompt_abs, MARK_PROMPT),
            _ => (b.output_abs, MARK_OUTPUT),
        };
        if starts != row {
            return;
        }
        self.late_mark = false;
        self.row_marks[cy] |= mark;
        self.row_cmd_id[cy] = b.id as i16;
        if mark != MARK_INPUT {
            // As with these marks in the first column: a line of its own.
            self.set_wrap_above(cy, false);
        }
    }

    /// A zero-width character joins the character before the cursor, as in VTE and kitty. In
    /// the first column that is the last one of the row above, if it goes on in this one.
    // `put_cp` runs for every character, and this does not.
    #[inline(never)]
    fn add_mark(&mut self, mark: u32) {
        let (mut r, mut c) = (self.cy, self.cx);
        if !self.wrap_pending {
            if c == 0 {
                if r == 0 || !self.row_wrapped[r - 1] {
                    return;
                }
                (r, c) = (r - 1, self.cols);
            }
            c -= 1;
        }
        if self.grid[r][c].comb == PADDING {
            c = c.saturating_sub(1);
        }
        if self.grid[r][c].attr & ATTR_SPACER != 0 {
            c = c.saturating_sub(1);
        }
        if self.marks.full() {
            let grids = self.grid.iter().chain(self.alt_grid.iter());
            let rows = grids.chain(self.sb.iter().map(|r| &r.cells));
            self.marks.keep(rows.flatten().map(|c| c.comb));
        }
        self.grid[r][c].comb = self.marks.add(self.grid[r][c].comb, mark);
    }

    fn put_cp(&mut self, cp: u32) {
        let typed = cp;
        let acs = if self.shift_out { self.g1_acs } else { self.g0_acs };
        let cp = if acs && (0x5F..=0x7E).contains(&cp) { map_acs(cp) } else { cp };
        let width = if cp < 0x7F {
            1
        } else {
            match char::from_u32(cp).map(unicode_width::UnicodeWidthChar::width) {
                Some(Some(0)) => return self.add_mark(cp),
                // C1 controls are not text.
                Some(None) => return,
                Some(Some(w)) => w.min(2),
                None => 1,
            }
        };
        let width = if self.cols < 2 { 1 } else { width };
        self.last_cp = typed;
        if self.wrap_pending {
            if self.autowrap {
                self.wrap_now();
            }
            self.wrap_pending = false;
        }
        if width == 2 && self.cx + 1 >= self.cols {
            // No room for both halves: wrap first, as xterm does. The column left over is
            // not part of the text, so what was in it goes.
            if self.autowrap {
                self.clear_region(self.cy, self.cx, self.cy, self.cx);
                self.grid[self.cy][self.cx].comb = PADDING;
                self.wrap_now();
            } else {
                self.cx = self.cols - 2;
            }
        }
        let (cy, cx) = (self.cy.min(MAX_ROWS - 1), self.cx.min(MAX_COLS - 1));
        if self.insert {
            self.shift_right(width);
            self.grid[cy][cx..cx + width].fill(Cell::BLANK);
        }
        self.break_wide(cy, cx);
        let attr = if width == 2 { self.cur_attr | ATTR_WIDE } else { self.cur_attr };
        self.grid[cy][cx] =
            Cell { ch: cp, fg: self.cur_fg, bg: self.cur_bg, attr, comb: 0, img: 0 };
        if width == 2 {
            self.break_wide(cy, cx + 1);
            self.grid[cy][cx + 1] = Cell {
                ch: b' ' as u32,
                fg: self.cur_fg,
                bg: self.cur_bg,
                attr: self.cur_attr | ATTR_SPACER,
                comb: 0,
                img: 0,
            };
        }
        if !self.in_alt && self.active_cmd_id > 0 && self.row_cmd_id[cy] <= 0 {
            self.row_cmd_id[cy] = self.active_cmd_id as i16;
        }
        if self.cx + width < self.cols {
            self.cx += width;
        } else {
            self.cx = self.cols - 1;
            self.wrap_pending = true;
        }
    }

    fn sgr(&mut self, buf: &[u8]) {
        let p = sgr_params(buf);
        let mut i = 0;
        while i < p.len() {
            let g = &p[i];
            let v = g[0];
            match v {
                0 => {
                    self.cur_fg = CSPEC_DEF_FG;
                    self.cur_bg = CSPEC_DEF_BG;
                    self.cur_attr = 0;
                }
                1 => self.cur_attr |= ATTR_BOLD,
                2 => self.cur_attr |= ATTR_DIM,
                3 => self.cur_attr |= ATTR_ITALIC,
                4 => {
                    self.cur_attr &= !ULINE_ALL;
                    self.cur_attr |= match g.get(1).copied().unwrap_or(1) {
                        0 => 0,
                        2 => ATTR_ULINE | ATTR_ULINE_DOUBLE,
                        3 => ATTR_ULINE | ATTR_ULINE_CURLY,
                        4 | 5 => ATTR_ULINE | ATTR_ULINE_DOTTED,
                        _ => ATTR_ULINE,
                    };
                }
                7 => self.cur_attr |= ATTR_REV,
                8 => self.cur_attr |= ATTR_INVIS,
                9 => self.cur_attr |= ATTR_STRIKE,
                21 => self.cur_attr = (self.cur_attr & !ULINE_ALL) | ATTR_ULINE | ATTR_ULINE_DOUBLE,
                22 => self.cur_attr &= !(ATTR_BOLD | ATTR_DIM),
                23 => self.cur_attr &= !ATTR_ITALIC,
                24 => self.cur_attr &= !ULINE_ALL,
                27 => self.cur_attr &= !ATTR_REV,
                28 => self.cur_attr &= !ATTR_INVIS,
                29 => self.cur_attr &= !ATTR_STRIKE,
                53 => self.cur_attr |= ATTR_OVERLINE,
                55 => self.cur_attr &= !ATTR_OVERLINE,
                30..=37 => self.cur_fg = cspec_idx((v - 30) as u8),
                39 => self.cur_fg = CSPEC_DEF_FG,
                40..=47 => self.cur_bg = cspec_idx((v - 40) as u8),
                49 => self.cur_bg = CSPEC_DEF_BG,
                90..=97 => self.cur_fg = cspec_idx((v - 90 + 8) as u8),
                100..=107 => self.cur_bg = cspec_idx((v - 100 + 8) as u8),
                // 58 is the underline colour: parsed so its numbers are skipped, not drawn.
                38 | 48 | 58 => {
                    let (color, used) = if g.len() > 1 {
                        (ext_color(&g[1..], true), 0)
                    } else {
                        let rest: Vec<i32> = p[i + 1..].iter().map(|g| g[0]).collect();
                        let c = ext_color(&rest, false);
                        let used = match rest.first() {
                            Some(5) if rest.len() >= 2 => 2,
                            Some(2) if rest.len() >= 4 => 4,
                            _ => 0,
                        };
                        (c, used)
                    };
                    i += used;
                    if let Some(c) = color {
                        match v {
                            38 => self.cur_fg = c,
                            48 => self.cur_bg = c,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn save_cursor(&mut self) {
        self.saved[self.in_alt as usize] = SavedCursor {
            cx: self.cx,
            cy: self.cy,
            wrap_pending: self.wrap_pending,
            fg: self.cur_fg,
            bg: self.cur_bg,
            attr: self.cur_attr,
            g0_acs: self.g0_acs,
            g1_acs: self.g1_acs,
            shift_out: self.shift_out,
            origin: self.origin,
        };
    }

    fn restore_cursor(&mut self) {
        let s = self.saved[self.in_alt as usize];
        self.origin = s.origin;
        // The margins may have changed since then. VT510, DECOM: "The cursor cannot move outside
        // of the margins." xterm keeps it above the bottom one only, and VTE and kitty not at all.
        let (top, bot) = self.cursor_rows();
        self.cx = s.cx.min(self.cols - 1);
        self.cy = s.cy.clamp(top, bot);
        // On a grid of another width, the saved column may not be the last one.
        self.wrap_pending = s.wrap_pending && s.cx + 1 == self.cols;
        self.cur_fg = s.fg;
        self.cur_bg = s.bg;
        self.cur_attr = s.attr;
        self.g0_acs = s.g0_acs;
        self.g1_acs = s.g1_acs;
        self.shift_out = s.shift_out;
    }

    /// Modes 47, 1047 and 1049. As in xterm, only 1049 (`cursor`) saves the cursor and
    /// brings it back; with the others it stays where it is.
    fn enter_alt(&mut self, enter: bool, cursor: bool) {
        let size = self.screen_sizes.map_or((self.cols, self.rows), |s| s[enter as usize]);
        if enter && !self.in_alt {
            if cursor {
                self.save_cursor();
                self.move_to(0, 0);
            }
            *self.alt_grid = *self.grid;
            self.main_wrapped = self.row_wrapped;
            self.main_size = (self.cols, self.rows);
            self.in_alt = true;
            self.alt_changed = true;
            self.gfx.alt.clear();
            self.clear_region(0, 0, MAX_ROWS - 1, MAX_COLS - 1);
            self.wrap_pending = false;
        } else if !enter && self.in_alt {
            *self.grid = *self.alt_grid;
            self.row_wrapped = self.main_wrapped;
            self.in_alt = false;
            self.alt_changed = true;
            self.gfx.alt.clear();
            // The main screen comes back at its own size, so that the resize below does
            // not push its rows away or drop a wrap that was pending there.
            if self.main_size != (self.cols, self.rows) {
                (self.cols, self.rows) = self.main_size;
                self.scroll_top = 0;
                self.scroll_bot = self.rows - 1;
            }
            if cursor {
                self.restore_cursor();
            } else {
                self.cx = self.cx.min(self.cols - 1);
                self.cy = self.cy.min(self.rows - 1);
                self.wrap_pending = false;
            }
        }
        self.resize(size.0, size.1);
    }

    fn capture_preview(&self, input_abs: u64, input_col: usize) -> String {
        if input_abs < self.sb_base_abs {
            return String::new();
        }
        let Some(row) = self.vrow((input_abs - self.sb_base_abs) as usize) else {
            return String::new();
        };
        let start = if input_col < row.cells.len() { input_col } else { 0 };
        let mut out = String::new();
        for c in &row.cells[start..] {
            if out.len() >= PREVIEW_MAX {
                break;
            }
            let ch = if (0x20..=0x7E).contains(&c.ch) { c.ch as u8 as char } else { ' ' };
            if out.is_empty() && ch == ' ' {
                continue;
            }
            out.push(ch);
        }
        out.truncate(out.trim_end_matches(' ').len());
        out
    }

    fn new_cmd(&mut self) -> usize {
        if self.cmds.len() >= CMD_CAP {
            self.cmds.pop_front();
        }
        let id = self.next_cmd_id;
        self.next_cmd_id += 1;
        if self.next_cmd_id > 30000 {
            self.next_cmd_id = 1;
        }
        self.cmds.push_back(CmdBlock {
            id,
            prompt_abs: 0,
            input_abs: 0,
            output_abs: 0,
            end_abs: 0,
            input_col: 0,
            has_output: false,
            state: CmdState::Prompt,
            exit_code: 0,
            preview: String::new(),
            cwd: None,
            end_col: None,
            started_at: None,
            duration_ms: None,
            command_text: None,
        });
        self.cmds.len() - 1
    }

    /// Adds the character in a cell with its marks, as text to copy or save. Hidden ones are
    /// spaces, and the right half of a wide one is nothing.
    pub fn push_text(&self, out: &mut String, cell: &Cell) {
        if cell.attr & ATTR_SPACER != 0 {
            return;
        }
        let ch = char::from_u32(cell.ch).unwrap_or(char::REPLACEMENT_CHARACTER);
        if cell.attr & ATTR_INVIS != 0 || ch.is_control() {
            out.push(' ');
            return;
        }
        out.push(ch);
        out.extend(self.marks.get(cell.comb).iter().filter_map(|&m| char::from_u32(m)));
    }

    /// The text of the cells, from the oldest row still there and up to `max_bytes`.
    pub fn extract_clean_span(
        &self,
        first: u64,
        last: u64,
        start_col: usize,
        end_col: Option<usize>,
        max_bytes: Option<usize>,
    ) -> Option<String> {
        let clamped_first = first.max(self.sb_base_abs);
        if clamped_first > last {
            return Some(String::new());
        }
        let mut out = String::new();
        for abs in clamped_first..=last {
            let row = abs.checked_sub(self.sb_base_abs).and_then(|n| self.vrow(n as usize))?;
            let len = row.text_len(end_col.filter(|_| abs == last));
            let from = if abs == first { start_col.min(len) } else { 0 };
            for cell in &row.cells[from..len] {
                let end = out.len();
                self.push_text(&mut out, cell);
                if max_bytes.is_some_and(|cap| out.len() > cap) {
                    out.truncate(end);
                    return Some(out);
                }
            }
            if !row.wrapped || abs == last {
                if let Some(cap) = max_bytes {
                    if out.len() + 1 > cap {
                        return Some(out);
                    }
                }
                out.push('\n');
            }
        }
        Some(out)
    }

    fn exec_osc(&mut self) {
        let osc = std::mem::take(&mut self.osc);
        if !std::mem::take(&mut self.osc_overflowed) {
            self.exec_osc_bytes(&osc);
        }
        self.osc = osc;
        self.osc.clear();
    }

    fn drop_osc(&mut self) {
        self.osc.clear();
        self.osc_overflowed = false;
    }

    fn color_reply(&mut self, what: &str, rgb: [u8; 3]) {
        let [r, g, b] = rgb.map(|v| v as u32 * 257);
        let end = if self.osc_bel { "\x07" } else { "\x1b\\" };
        let rep = format!("\x1b]{what};rgb:{r:04x}/{g:04x}/{b:04x}{end}");
        self.replies.extend_from_slice(rep.as_bytes());
    }

    /// OSC 4 (`4;n;?;m;?`), 10, 11 and 12 queries. Setting colours is not supported.
    fn color_query(&mut self, osc: &[u8]) -> bool {
        let text = String::from_utf8_lossy(osc);
        let mut parts = text.split(';');
        match parts.next() {
            Some("4") => {
                let rest: Vec<&str> = parts.collect();
                for pair in rest.chunks(2) {
                    if let [idx, "?"] = pair {
                        if let Ok(i) = idx.parse::<u8>() {
                            self.color_reply(&format!("4;{i}"), self.colors.ansi[i as usize]);
                        }
                    }
                }
                true
            }
            Some(n @ ("10" | "11" | "12")) => {
                // `10;?;?` asks for 10 and then 11, and so on.
                for (code, q) in (n.parse::<u32>().unwrap_or(10)..).zip(parts) {
                    if q == "?" && code <= 12 {
                        let rgb = match code {
                            10 => self.colors.fg,
                            11 => self.colors.bg,
                            _ => self.colors.cursor,
                        };
                        self.color_reply(&code.to_string(), rgb);
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn mark_row(&mut self, cy: usize, mark: u8, id: i32, late: bool) {
        self.late_mark = late;
        if !late {
            self.row_marks[cy] |= mark;
            self.row_cmd_id[cy] = id as i16;
        }
    }

    fn exec_osc_bytes(&mut self, osc: &[u8]) {
        if self.color_query(osc) {
            return;
        }
        if osc.starts_with(b"0;") || osc.starts_with(b"2;") {
            self.title = osc[2..]
                .iter()
                .filter(|b| (0x20..=0x7E).contains(*b))
                .take(TITLE_MAX)
                .map(|&b| b as char)
                .collect();
            return;
        }
        if self.in_alt || !osc.starts_with(b"133;") {
            return;
        }
        let arg = &osc[4..];
        let (cur_abs, cx) = self.next_place();
        let cy = self.cy.min(MAX_ROWS - 1);
        let late = self.wrap_pending && self.autowrap;
        if self.cx == 0 && matches!(arg.first(), Some(b'A' | b'C')) {
            // A prompt and an output start a line of their own. zsh fills the row before its
            // prompt with spaces (PROMPT_SP), which wrap when the output had no line end.
            self.set_wrap_above(cy, false);
        }
        match arg.first() {
            Some(b'A') => {
                let mut reuse = false;
                let mut finished_id = None;
                if let Some(last) = self.cmds.back_mut() {
                    if !last.has_output && last.state == CmdState::Prompt {
                        reuse = true;
                    } else if last.state == CmdState::Running {
                        last.state = CmdState::Done;
                        last.end_abs =
                            if cur_abs > last.output_abs { cur_abs - 1 } else { last.output_abs };
                        last.duration_ms = last.started_at.map(|t| t.elapsed().as_millis() as u64);
                        if last.has_output {
                            finished_id = Some(last.id);
                        }
                    }
                }
                if let Some(id) = finished_id {
                    self.completed_cmds.push(id);
                }
                let idx = if reuse { self.cmds.len() - 1 } else { self.new_cmd() };
                let b = &mut self.cmds[idx];
                b.prompt_abs = cur_abs;
                b.input_abs = cur_abs;
                b.output_abs = cur_abs;
                b.end_abs = cur_abs;
                b.input_col = cx;
                b.has_output = false;
                b.state = CmdState::Prompt;
                b.exit_code = 0;
                b.preview.clear();
                b.cwd = None;
                b.end_col = None;
                b.started_at = None;
                b.duration_ms = None;
                b.command_text = None;
                let id = b.id;
                self.active_cmd_id = id;
                self.mark_row(cy, MARK_PROMPT, id, late);
            }
            Some(b'B') => {
                if let Some(b) = self.cmd_by_id_mut(self.active_cmd_id) {
                    b.input_abs = cur_abs;
                    b.input_col = cx;
                    let id = b.id;
                    self.mark_row(cy, MARK_INPUT, id, late);
                }
            }
            Some(b'C') => {
                if self.cmd_by_id(self.active_cmd_id).is_none() {
                    let idx = self.new_cmd();
                    let b = &mut self.cmds[idx];
                    b.prompt_abs = cur_abs;
                    b.input_abs = cur_abs;
                    self.active_cmd_id = b.id;
                }
                let Some(pos) = self.cmds.iter().position(|b| b.id == self.active_cmd_id) else {
                    return;
                };
                let input_abs = self.cmds[pos].input_abs;
                let input_col = self.cmds[pos].input_col;
                // Nothing was typed after an input that starts on a row of its own. What is
                // there now is older text.
                let preview = if (cur_abs, cx, input_col) == (input_abs, 0, 0) {
                    String::new()
                } else {
                    self.capture_preview(input_abs, input_col)
                };
                let output_abs = if cur_abs == input_abs && cx > 0 { cur_abs + 1 } else { cur_abs };
                let command_text = if output_abs > input_abs {
                    self.extract_clean_span(input_abs, output_abs - 1, input_col, None, Some(4096))
                        .map(|s| s.trim().replace('\n', "\\n"))
                } else {
                    Some(preview.clone())
                };
                let b = &mut self.cmds[pos];
                b.preview = preview;
                b.command_text = command_text;
                b.output_abs = output_abs;
                b.end_abs = b.output_abs;
                b.has_output = true;
                b.state = CmdState::Running;
                b.started_at = Some(std::time::Instant::now());
                b.duration_ms = None;
                let id = b.id;
                self.mark_row(cy, MARK_OUTPUT, id, late);
            }
            Some(b'D') => {
                let ec = if arg.get(1) == Some(&b';') { atoi(&arg[2..]) } else { 0 };
                // The end is behind the last character, and not where the next one goes.
                let cur_abs = self.cur_abs_row(self.cy);
                let cx = self.cx + usize::from(self.wrap_pending);
                let mut finished_id = None;
                if let Some(b) = self.cmd_by_id_mut(self.active_cmd_id) {
                    let was_done = b.state == CmdState::Done;
                    b.exit_code = ec;
                    b.state = CmdState::Done;
                    let mut end_r =
                        if cx == 0 && cur_abs > b.output_abs { cur_abs - 1 } else { cur_abs };
                    if end_r < b.output_abs {
                        end_r = b.output_abs;
                    }
                    b.end_abs = end_r;
                    b.end_col = (end_r == cur_abs).then_some(cx);
                    b.duration_ms = b.started_at.map(|t| t.elapsed().as_millis() as u64);
                    if !was_done && b.has_output {
                        finished_id = Some(b.id);
                    }
                    self.row_marks[cy] |= MARK_DONE;
                }
                if let Some(id) = finished_id {
                    self.completed_cmds.push(id);
                }
            }
            _ => {}
        }
    }

    fn exec_csi(&mut self, fin: u8) {
        let csi = std::mem::take(&mut self.csi);
        self.exec_csi_bytes(&csi, fin);
        self.last_cp = 0;
        self.csi = csi;
        self.csi.clear();
    }

    fn exec_csi_bytes(&mut self, buf: &[u8], fin: u8) {
        let lead = buf.first().copied().unwrap_or(0);
        if matches!(lead, b'>' | b'=' | b'<') {
            if lead == b'>' && fin == b'c' {
                self.replies.extend_from_slice(b"\x1b[>0;10;1c");
            } else if lead == b'>' && fin == b'q' && matches!(&buf[1..], b"" | b"0") {
                let rep = format!("\x1bP>|cz-term({})\x1b\\", crate::VERSION_NUM);
                self.replies.extend_from_slice(rep.as_bytes());
            }
            return;
        }
        if buf == b"!" && fin == b'p' {
            self.soft_reset();
            return;
        }
        // Other sequences with intermediate bytes (' ', '$', '"', '\'', '*', '+') are ignored.
        if buf.iter().any(|b| (0x20..=0x2F).contains(b)) {
            #[cfg(feature = "test-queries")]
            self.rect_checksum(buf, fin);
            return;
        }
        let private = lead == b'?';
        let params = parse_params(if private { &buf[1..] } else { buf });
        let np = params.len();
        let p0 = if np >= 1 && params[0] > 0 { params[0] as usize } else { 1 };
        let p1 = if np >= 2 && params[1] > 0 { params[1] as usize } else { 1 };

        if private {
            if fin == b'S' && np >= 2 {
                self.xtsmgraphics(params[0], params[1]);
            }
            if fin == b'h' || fin == b'l' {
                let set = fin == b'h';
                for &p in &params {
                    match p {
                        1 => self.app_cursor = set,
                        6 => {
                            self.origin = set;
                            self.move_to(0, 0);
                        }
                        7 => {
                            self.autowrap = set;
                            self.wrap_pending &= set;
                        }
                        25 => self.cursor_vis = set,
                        45 => self.reverse_wrap = set,
                        47 | 1047 | 1049 => self.enter_alt(set, p == 1049),
                        2004 => self.bracketed_paste = set,
                        _ => {}
                    }
                }
            }
            return;
        }

        let (rows, cols) = (self.rows, self.cols);
        match fin {
            b'A' => self.move_up(p0),
            b'B' => self.move_down(p0),
            b'C' => {
                self.cx = (self.cx + p0).min(cols - 1);
                self.wrap_pending = false;
            }
            b'D' => self.move_left(p0),
            b'E' => {
                self.move_down(p0);
                self.cx = 0;
            }
            b'F' => {
                self.move_up(p0);
                self.cx = 0;
            }
            b'G' => {
                self.cx = (p0 - 1).min(cols - 1);
                self.wrap_pending = false;
            }
            b'd' => self.move_to(p0 - 1, self.cx),
            b'H' | b'f' => self.move_to(p0 - 1, p1 - 1),
            b'I' => self.next_tab(p0),
            b'Z' => self.previous_tab(p0),
            b'g' => match params.first().copied().unwrap_or(0) {
                0 => self.tabs &= !(1 << self.cx),
                // Only on the screen, as in VTE: a wider one still has stops after them.
                3 => self.tabs &= u128::MAX << cols,
                _ => {}
            },
            b'J' => match params.first().copied().unwrap_or(0) {
                0 => {
                    self.clear_region(self.cy, self.cx, rows - 1, cols - 1);
                    self.wrap_pending = false;
                    if (self.cx, self.cy) == (0, 0) {
                        self.commands_left_the_screen();
                    }
                }
                1 => {
                    self.set_wrap_above(0, false);
                    self.clear_region(0, 0, self.cy, self.cx);
                    self.wrap_pending = false;
                }
                2 => {
                    // As in kitty, clearing the screen removes the images on it.
                    let t0 = self.screen_top();
                    self.gfx.clear_rows(self.in_alt, t0, t0 + rows as i64 - 1);
                    self.set_wrap_above(0, false);
                    self.clear_region(0, 0, rows - 1, cols - 1);
                    self.wrap_pending = false;
                    self.commands_left_the_screen();
                }
                3 => {
                    // Also from the alternate screen, as in xterm and VTE.
                    self.sb_base_abs += self.sb.len() as u64;
                    self.sb.clear();
                    self.gfx.prune(self.cur_abs_row(0) as i64, self.cell);
                    self.commands_left_the_scrollback();
                }
                _ => {}
            },
            b'K' => {
                let cy = self.cy;
                match params.first().copied().unwrap_or(0) {
                    // Nothing with a wrap pending, as in VTE and kitty: grep and many
                    // prompts send EL 0 after the text, and a row that is exactly full
                    // would lose its last character.
                    0 if self.wrap_pending => {}
                    0 => self.clear_region(cy, self.cx, cy, cols - 1),
                    1 => {
                        self.clear_region(cy, 0, cy, self.cx);
                        self.wrap_pending = false;
                    }
                    2 => {
                        self.clear_region(cy, 0, cy, cols - 1);
                        self.wrap_pending = false;
                    }
                    _ => {}
                }
            }
            b'X' => {
                let end = (self.cx + p0 - 1).min(cols - 1);
                let cy = self.cy;
                self.clear_region(cy, self.cx, cy, end);
                self.wrap_pending = false;
            }
            b'L' => {
                if self.cy >= self.scroll_top && self.cy <= self.scroll_bot {
                    self.scroll_down(self.cy, self.scroll_bot, p0);
                    self.cx = 0;
                    self.wrap_pending = false;
                }
            }
            b'M' => {
                if self.cy >= self.scroll_top && self.cy <= self.scroll_bot {
                    self.scroll_up(self.cy, self.scroll_bot, p0);
                    self.cx = 0;
                    self.wrap_pending = false;
                }
            }
            b'@' => {
                let cx = self.cx.min(cols - 1);
                let n = p0.min(cols - cx);
                let cy = self.cy;
                self.shift_right(n);
                self.clear_region(cy, cx, cy, cx + n - 1);
                self.wrap_pending = false;
            }
            b'P' => {
                let cx = self.cx.min(cols - 1);
                let n = p0.min(cols - cx);
                let cy = self.cy;
                self.clear_region(cy, cx, cy, cx + n - 1);
                if self.grid[cy][cols - 1].comb == PADDING {
                    self.grid[cy][cols - 1].comb = 0;
                }
                self.grid[cy][cx..cols].rotate_left(n);
                self.row_wrapped[cy] = false;
                self.wrap_pending = false;
            }
            b'b' if self.last_cp != 0 => {
                // The count can be huge. This is enough to fill the screen.
                for _ in 0..p0.min(cols * rows) {
                    self.put_cp(self.last_cp);
                }
            }
            b'S' => self.scroll_up(self.scroll_top, self.scroll_bot, p0),
            b'T' => self.scroll_down(self.scroll_top, self.scroll_bot, p0),
            b'r' => {
                let top = if np >= 1 && params[0] > 0 { params[0] as usize - 1 } else { 0 };
                let bot = if np >= 2 && params[1] > 0 { params[1] as usize } else { rows };
                // A bottom past the screen means its last row, as in `CSI 1 ; 999 r`.
                let bot = bot.min(rows) - 1;
                if top < bot {
                    self.scroll_top = top;
                    self.scroll_bot = bot;
                    self.move_to(0, 0);
                }
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            b'm' => self.sgr(buf),
            b'h' | b'l' if params.contains(&4) => self.insert = fin == b'h',
            b'n' => match params.first() {
                Some(5) => self.replies.extend_from_slice(b"\x1b[0n"),
                Some(6) => {
                    let row = self.cy - self.cursor_rows().0;
                    let rep = format!("\x1b[{};{}R", row + 1, self.cx + 1);
                    self.replies.extend_from_slice(rep.as_bytes());
                }
                _ => {}
            },
            // VT220 with ANSI colour.
            b'c' if params.first().is_none_or(|&p| p == 0) => {
                self.replies.extend_from_slice(b"\x1b[?62;4;22c")
            }
            b't' => {
                let (cw, ch) = self.cell;
                let rep = match params.first() {
                    Some(14) => format!("\x1b[4;{};{}t", rows * ch, cols * cw),
                    Some(16) => format!("\x1b[6;{ch};{cw}t"),
                    Some(18) => format!("\x1b[8;{rows};{cols}t"),
                    Some(19) => format!("\x1b[9;{rows};{cols}t"),
                    _ => String::new(),
                };
                self.replies.extend_from_slice(rep.as_bytes());
            }
            _ => {}
        }
    }

    /// XTSMGRAPHICS: sixel colour registers (item 1) and the largest picture
    /// (item 2, the grid in pixels). Only reads are supported; a set gets the same
    /// answer back.
    fn xtsmgraphics(&mut self, item: i32, action: i32) {
        let (cw, ch) = self.cell;
        let rep = match (item, action) {
            (1, 1..=4) => "\x1b[?1;0;256S".to_string(),
            (2, 1..=4) => format!("\x1b[?2;0;{};{}S", self.cols * cw, self.rows * ch),
            (2, _) | (1, _) => format!("\x1b[?{item};2;0S"),
            _ => format!("\x1b[?{item};1;0S"),
        };
        self.replies.extend_from_slice(rep.as_bytes());
    }

    /// The first and last row that the cursor can be sent to.
    fn cursor_rows(&self) -> (usize, usize) {
        if self.origin {
            (self.scroll_top, self.scroll_bot)
        } else {
            (0, self.rows - 1)
        }
    }

    /// CUP: goes to a row and column, counted from 0.
    fn move_to(&mut self, row: usize, col: usize) {
        let (top, bot) = self.cursor_rows();
        self.cy = (top + row).min(bot);
        self.cx = col.min(self.cols - 1);
        self.wrap_pending = false;
    }

    /// CUU and CUD stop at a margin when they start on its inner side, and else at the edge of
    /// the screen.
    fn move_up(&mut self, n: usize) {
        let stop = if self.cy >= self.scroll_top { self.scroll_top } else { 0 };
        self.cy = self.cy.saturating_sub(n).max(stop);
        self.wrap_pending = false;
    }

    fn move_down(&mut self, n: usize) {
        let stop = if self.cy <= self.scroll_bot { self.scroll_bot } else { self.rows - 1 };
        self.cy = (self.cy + n).min(stop);
        self.wrap_pending = false;
    }

    /// BS and CUB. Reverse wrap needs autowrap too, and goes back only over a soft wrap, as in
    /// xterm since patch 383 (`CursorBack`). A pending wrap takes the first step.
    fn move_left(&mut self, mut n: usize) {
        if self.reverse_wrap && self.autowrap {
            n -= usize::from(self.wrap_pending);
            let top = self.cursor_rows().0;
            while n > self.cx && self.cy > top && self.row_wrapped[self.cy - 1] {
                n -= self.cx + 1;
                self.cy -= 1;
                self.cx = self.cols - 1;
            }
        }
        self.cx = self.cx.saturating_sub(n);
        self.wrap_pending = false;
    }

    fn next_tab(&mut self, n: usize) {
        for _ in 0..n.min(self.cols) {
            let after = self.tabs & (u128::MAX << (self.cx + 1));
            self.cx = (after.trailing_zeros() as usize).min(self.cols - 1);
        }
        self.wrap_pending = false;
    }

    fn previous_tab(&mut self, n: usize) {
        for _ in 0..n.min(self.cols) {
            let before = self.tabs & ((1 << self.cx) - 1);
            self.cx = before.checked_ilog2().unwrap_or(0) as usize;
        }
        self.wrap_pending = false;
    }

    fn index_down(&mut self) {
        if self.cy == self.scroll_bot {
            self.scroll_up(self.scroll_top, self.scroll_bot, 1);
        } else if self.cy < self.rows - 1 {
            self.cy += 1;
        }
    }

    fn exec_esc(&mut self, b: u8) {
        self.state = State::Ground;
        if b != b'[' {
            self.last_cp = 0;
        }
        match b {
            b'[' => {
                self.state = State::Csi;
                self.csi.clear();
            }
            b']' => {
                self.state = State::Osc;
                self.drop_osc();
            }
            b'P' => {
                self.state = State::DcsEntry;
                self.dcs_head.clear();
            }
            b'_' => self.begin_str(StrKind::Apc),
            b'X' | b'^' => self.begin_str(StrKind::Skip),
            0x20..=0x2F => self.state = State::EscInter(b),
            b'H' => self.tabs |= 1 << self.cx,
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => {
                self.wrap_pending = false;
                self.index_down();
            }
            b'M' => {
                self.wrap_pending = false;
                if self.cy == self.scroll_top {
                    self.scroll_down(self.scroll_top, self.scroll_bot, 1);
                } else if self.cy > 0 {
                    self.cy -= 1;
                }
            }
            b'E' => {
                self.row_wrapped[self.cy] = false;
                self.cx = 0;
                self.wrap_pending = false;
                self.index_down();
            }
            b'c' => self.full_reset(),
            _ => {}
        }
    }

    /// Feeds bytes from the program.
    pub fn feed(&mut self, buf: &[u8]) {
        let mut i = 0;
        while i < buf.len() {
            if self.state == State::Str {
                // String data goes in whole runs, up to the next ESC, CAN or SUB.
                let rest = &buf[i..];
                let end = |b: &u8| matches!(b, 0x18 | 0x1A | 0x1B);
                let n = rest.iter().position(end).unwrap_or(rest.len());
                if n > 0 {
                    self.str_data(&rest[..n]);
                    i += n;
                    continue;
                }
            }
            self.step(buf[i]);
            i += 1;
        }
    }

    fn begin_str(&mut self, kind: StrKind) {
        self.state = State::Str;
        self.str_kind = kind;
        self.str_buf.clear();
    }

    fn str_data(&mut self, data: &[u8]) {
        if let (StrKind::Sixel, Some(s)) = (self.str_kind, self.sixel.as_mut()) {
            s.feed(data);
            return;
        }
        let cap = match self.str_kind {
            StrKind::Skip | StrKind::Sixel => 0,
            StrKind::Tcap => TCAP_MAX,
            StrKind::Apc => gfx::MAX_DATA,
        };
        let room = cap.saturating_sub(self.str_buf.len());
        self.str_buf.extend_from_slice(&data[..data.len().min(room)]);
    }

    fn end_str(&mut self) {
        self.state = State::Ground;
        let data = std::mem::take(&mut self.str_buf);
        match self.str_kind {
            StrKind::Tcap => self.xtgettcap(&data),
            StrKind::Apc if data.first() == Some(&b'G') => self.kitty(&data[1..]),
            StrKind::Sixel => {
                if let Some(pic) = self.sixel.take().and_then(|s| s.finish()) {
                    self.place_sixel(pic);
                }
            }
            _ => {}
        }
        // Keep a small buffer; image data can be megabytes.
        if data.capacity() <= 4096 {
            self.str_buf = data;
            self.str_buf.clear();
        }
    }

    /// CAN or SUB in an OSC or another string: it does nothing.
    fn cancel_str(&mut self) {
        self.state = State::Ground;
        self.drop_osc();
        self.sixel = None;
        // Image data can be megabytes.
        self.str_buf = Vec::new();
    }

    /// Cuts a sixel picture into cell tiles from the cursor down, scrolling at the
    /// bottom. Text written over a cell later replaces its tile, as in xterm. The
    /// cursor ends on the line below the picture.
    fn place_sixel(&mut self, (w, h, px): (usize, usize, Vec<u32>)) {
        let (cw, ch) = (self.cell.0.max(1), self.cell.1.max(1));
        let start = self.cx;
        let (ncols, nrows) = (w.div_ceil(cw), h.div_ceil(ch));
        for r in 0..nrows {
            if r > 0 {
                self.index_down();
            }
            let cy = self.cy.min(MAX_ROWS - 1);
            for c in 0..ncols.min(self.cols.saturating_sub(start)) {
                let mut tile = vec![0u32; cw * ch];
                for ty in 0..ch {
                    let y = r * ch + ty;
                    if y >= h {
                        break;
                    }
                    let (x0, x1) = (c * cw, (c * cw + cw).min(w));
                    tile[ty * cw..ty * cw + (x1 - x0)].copy_from_slice(&px[y * w + x0..y * w + x1]);
                }
                if tile.iter().all(|&p| p >> 24 == 0) {
                    continue;
                }
                // Clear pixels show the picture that was there before.
                let old = self.grid[cy][start + c].img;
                if let Some(prev) = self.gfx.tiles.get(&old).filter(|t| t.px.len() == tile.len()) {
                    for (p, &q) in tile.iter_mut().zip(prev.px.iter()) {
                        if *p >> 24 == 0 {
                            *p = q;
                        }
                    }
                }
                let id = self.gfx.add_tile(Tile { w: cw as u16, h: ch as u16, px: tile });
                self.grid[cy][start + c].img = id;
            }
        }
        self.index_down();
        self.cx = start.min(self.cols - 1);
        self.wrap_pending = false;
        if self.gfx.tiles_full() {
            let mut used = std::collections::HashSet::new();
            let grids = self.grid.iter().chain(self.alt_grid.iter());
            for c in grids.flatten().chain(self.sb.iter().flat_map(|r| r.cells.iter())) {
                if c.img != 0 {
                    used.insert(c.img);
                }
            }
            self.gfx.keep_tiles(&used);
        }
    }

    fn kitty(&mut self, body: &[u8]) {
        let ctx = gfx::Ctx {
            cx: self.cx,
            cy: self.cy,
            cell: self.cell,
            top: self.screen_top(),
            alt: self.in_alt,
        };
        let out = self.gfx.kitty(body, &ctx);
        self.replies.extend_from_slice(&out.reply);
        // After an image the cursor goes to the cell right of its bottom-right
        // corner, as in kitty.
        if let Some((cols, rows)) = out.cursor {
            for _ in 1..rows {
                self.index_down();
            }
            self.cx += cols;
            if self.cx >= self.cols {
                self.cx = 0;
                self.index_down();
            }
            self.wrap_pending = false;
        }
    }

    /// XTGETTCAP: names in hex, split by `;`. Only a few capabilities are known.
    fn xtgettcap(&mut self, data: &[u8]) {
        for hex in data.split(|&b| b == b';').filter(|h| !h.is_empty()) {
            let name = unhex(hex);
            let value = match name.as_deref() {
                Some(b"RGB" | b"rgb") => Some("8/8/8"),
                Some(b"Co" | b"colors") => Some("256"), // PALETTE; not-a-panel-dimension
                _ => None,
            };
            let hex = String::from_utf8_lossy(hex);
            let rep = match value {
                Some(v) => {
                    let v: String = v.bytes().map(|b| format!("{b:02X}")).collect();
                    format!("\x1bP1+r{hex}={v}\x1b\\")
                }
                None => format!("\x1bP0+r{hex}\x1b\\"),
            };
            self.replies.extend_from_slice(rep.as_bytes());
        }
    }

    fn step(&mut self, b: u8) {
        if self.utf8_rem > 0 {
            if (self.utf8_next.0..=self.utf8_next.1).contains(&b) {
                self.utf8_cp = (self.utf8_cp << 6) | (b & 0x3F) as u32;
                self.utf8_rem -= 1;
                self.utf8_next = (0x80, 0xBF);
                if self.utf8_rem == 0 {
                    self.put_cp(self.utf8_cp);
                }
                return;
            }
            // The character is cut off, and `b` starts something new.
            self.utf8_rem = 0;
            self.put_cp(char::REPLACEMENT_CHARACTER as u32);
        }
        match self.state {
            State::Osc | State::OscEsc | State::Str | State::StrEsc if matches!(b, 0x18 | 0x1A) => {
                self.cancel_str();
                return;
            }
            State::Osc => {
                if b == 0x07 {
                    self.osc_bel = true;
                    self.exec_osc();
                    self.state = State::Ground;
                } else if b == 0x1B {
                    self.state = State::OscEsc;
                } else if self.osc.len() >= OSC_MAX {
                    self.osc_overflowed = true;
                    self.osc = Vec::new();
                } else if !self.osc_overflowed {
                    self.osc.push(b);
                }
                return;
            }
            State::OscEsc => {
                if b == b'\\' {
                    self.osc_bel = false;
                    self.exec_osc();
                    self.state = State::Ground;
                    return;
                }
                // Any other escape ends an OSC that was cut off. Half a command must not run.
                self.drop_osc();
                self.state = State::Esc;
            }
            State::Str => {
                if b == 0x1B {
                    self.state = State::StrEsc;
                } else {
                    self.str_data(&[b]);
                }
                return;
            }
            State::StrEsc => {
                // ST ends the string; any other ESC ends it and starts a new sequence.
                self.end_str();
                if b == b'\\' {
                    return;
                }
                self.state = State::Esc;
            }
            _ => {}
        }
        if b == 0x1B {
            self.state = State::Esc;
            return;
        }
        if b < 0x20 {
            // Only a character right before REP is repeated, as in xterm and VTE.
            self.last_cp = 0;
        }
        match self.state {
            State::Ground => {}
            _ if matches!(b, 0x18 | 0x1A) => {
                self.state = State::Ground;
                return;
            }
            State::DcsEntry => {
                match b {
                    0x20..=0x3F if self.dcs_head.len() < DCS_HEAD_MAX => self.dcs_head.push(b),
                    0x40..=0x7E => {
                        let head = self.dcs_head.as_slice();
                        let kind = match (head, b) {
                            (b"+", b'q') => StrKind::Tcap,
                            (_, b'q') if head.iter().all(|c| c.is_ascii_digit() || *c == b';') => {
                                self.sixel = Some(Box::new(Sixel::new()));
                                StrKind::Sixel
                            }
                            _ => StrKind::Skip,
                        };
                        self.begin_str(kind);
                    }
                    _ => {}
                }
                return;
            }
            // Other controls run at once, and the sequence goes on.
            _ if b < 0x20 => {}
            _ if b == 0x7F => return,
            // Not part of any escape sequence: it is text again.
            State::Esc | State::EscInter(_) if b >= 0x80 => self.state = State::Ground,
            State::Esc => {
                self.exec_esc(b);
                return;
            }
            State::EscInter(inter) => {
                if b < 0x30 {
                    self.state = State::EscInter(0);
                    return;
                }
                match inter {
                    b'(' => self.g0_acs = b == b'0',
                    b')' => self.g1_acs = b == b'0',
                    _ => {}
                }
                self.state = State::Ground;
                return;
            }
            State::Csi => {
                if (0x40..=0x7E).contains(&b) {
                    self.exec_csi(b);
                    self.state = State::Ground;
                } else if self.csi.len() < CSI_MAX {
                    self.csi.push(b);
                } else {
                    self.state = State::CsiIgnore;
                }
                return;
            }
            State::CsiIgnore => {
                if (0x40..=0x7E).contains(&b) {
                    self.state = State::Ground;
                }
                return;
            }
            _ => {}
        }

        match b {
            b'\r' => {
                self.cx = 0;
                self.wrap_pending = false;
                return;
            }
            b'\n' | 0x0B | 0x0C => {
                self.row_wrapped[self.cy] = false;
                self.wrap_pending = false;
                self.index_down();
                self.put_late_mark();
                let cy = self.cy;
                if !self.in_alt && self.active_cmd_id > 0 && self.row_cmd_id[cy] <= 0 {
                    self.row_cmd_id[cy] = self.active_cmd_id as i16;
                }
                return;
            }
            0x08 => {
                self.move_left(1);
                return;
            }
            b'\t' => {
                self.next_tab(1);
                return;
            }
            0x0E => {
                self.shift_out = true;
                return;
            }
            0x0F => {
                self.shift_out = false;
                return;
            }
            _ if b < 0x20 || b == 0x7F => return,
            _ => {}
        }

        if b & 0x80 == 0 {
            self.put_cp(b as u32);
            return;
        }
        // RFC 3629, section 4.
        self.utf8_next = match b {
            0xE0 => (0xA0, 0xBF),
            0xED => (0x80, 0x9F),
            0xF0 => (0x90, 0xBF),
            0xF4 => (0x80, 0x8F),
            _ => (0x80, 0xBF),
        };
        match b {
            0xC2..=0xDF => {
                self.utf8_cp = (b & 0x1F) as u32;
                self.utf8_rem = 1;
            }
            0xE0..=0xEF => {
                self.utf8_cp = (b & 0x0F) as u32;
                self.utf8_rem = 2;
            }
            0xF0..=0xF4 => {
                self.utf8_cp = (b & 0x07) as u32;
                self.utf8_rem = 3;
            }
            _ => self.put_cp(char::REPLACEMENT_CHARACTER as u32),
        }
    }
}

/// Read-only views of private state for the tests in `tests/`, which build this file into
/// their own crate. No release build has them.
#[cfg(any(test, feature = "test-queries"))]
#[allow(dead_code)]
impl Term {
    /// The row that DECRC goes to, and whether it turns origin mode on.
    pub fn saved_row(&self) -> (usize, bool) {
        let s = &self.saved[self.in_alt as usize];
        (s.cy, s.origin)
    }

    /// The attributes of the pen.
    pub fn pen_attr(&self) -> u16 {
        self.cur_attr
    }

    /// DEC's last column flag: the next printed character wraps first.
    pub fn wrap_pending(&self) -> bool {
        self.wrap_pending
    }

    /// The scroll region's first and last row, from 0.
    pub fn margins(&self) -> (usize, usize) {
        (self.scroll_top, self.scroll_bot)
    }

    /// Bytes held for a sequence that has not ended.
    pub fn held_bytes(&self) -> usize {
        self.csi.capacity()
            + self.osc.capacity()
            + self.dcs_head.capacity()
            + self.str_buf.capacity()
    }
}

/// DECRQCRA (`CSI Pi ; Pg ; Pt ; Pl ; Pb ; Pr * y`), which esctest2 reads the screen with.
/// It tells any program what other programs printed, so a release build must not have it.
#[cfg(feature = "test-queries")]
impl Term {
    /// The checksum is the negated 16-bit sum of the characters and their marks, as on a VT420
    /// and in xterm before patch 279. An erased cell counts as a space. Attributes are left
    /// out, because esctest2 compares characters only.
    fn rect_checksum(&mut self, buf: &[u8], fin: u8) {
        let Some(args) = buf.strip_suffix(b"*").filter(|_| fin == b'y') else { return };
        let params = parse_params(args);
        let at = |i: usize, default: usize| match params.get(i) {
            Some(&v) if v > 0 => v as usize,
            _ => default,
        };
        let (top, left) = (at(2, 1), at(3, 1));
        let (bottom, right) = (at(4, self.rows).min(self.rows), at(5, self.cols).min(self.cols));
        let mut sum = 0u16;
        for r in top..=bottom {
            for c in left..=right {
                let cell = &self.grid[r - 1][c - 1];
                let marks = self.marks.get(cell.comb).iter();
                sum =
                    marks.fold(sum.wrapping_add(cell.ch as u16), |s, &m| s.wrapping_add(m as u16));
            }
        }
        // run-conformance.sh looks for this text in the release build.
        std::hint::black_box("cz-term answers DECRQCRA");
        let rep = format!("\x1bP{}!~{:04X}\x1b\\", at(0, 0), sum.wrapping_neg());
        self.replies.extend_from_slice(rep.as_bytes());
    }
}

/// A row of the whole view (scrollback or screen).
pub struct VRow<'a> {
    pub cells: &'a [Cell],
    pub wrapped: bool,
    pub marks: u8,
    pub cmd_id: i16,
}

impl VRow<'_> {
    /// How many of the cells before `end`, or of all, are text. In a row that goes on in the
    /// next one all are, but for the padding. In others the blanks at the end are not.
    pub fn text_len(&self, end: Option<usize>) -> usize {
        match end {
            None if self.wrapped => {
                let padded = self.cells.last().is_some_and(|c| c.comb == PADDING);
                self.cells.len() - usize::from(padded)
            }
            _ => trimmed_len(self.cells, end.unwrap_or(MAX_COLS)),
        }
    }
}

pub fn trimmed_len(row: &[Cell], max_c: usize) -> usize {
    let text = |c: &Cell| (c.ch != b' ' as u32 && c.ch != 0) || !matches!(c.comb, 0 | PADDING);
    row.iter().take(max_c).rposition(text).map_or(0, |i| i + 1)
}

/// CSI parameters: numbers split by `;` or `:`, an empty field is 0, a trailing
/// separator adds nothing, other bytes are skipped. `CSI_MAX` limits their number.
fn parse_params(s: &[u8]) -> Vec<i32> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if s[i].is_ascii_digit() {
            let mut v: i64 = 0;
            while i < s.len() && s[i].is_ascii_digit() {
                v = (v * 10 + (s[i] - b'0') as i64).min(i32::MAX as i64);
                i += 1;
            }
            out.push(v as i32);
            if i < s.len() && (s[i] == b';' || s[i] == b':') {
                i += 1;
            }
        } else if s[i] == b';' || s[i] == b':' {
            out.push(0);
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

/// SGR parameters: `;` splits parameters and `:` splits one into sub-parameters
/// (`4:3`, `38:2::r:g:b`). An empty field is 0, and a trailing `;` adds nothing.
/// Every parameter has at least one number. `CSI_MAX` limits how many there are.
fn sgr_params(s: &[u8]) -> Vec<Vec<i32>> {
    let mut out: Vec<Vec<i32>> = vec![Vec::new()];
    let mut cur: Option<i64> = None;
    for &b in s {
        match b {
            b'0'..=b'9' => {
                cur = Some((cur.unwrap_or(0) * 10 + (b - b'0') as i64).min(i32::MAX as i64));
            }
            b':' => {
                let last = out.last_mut().expect("never empty");
                last.push(cur.take().unwrap_or(0) as i32);
            }
            b';' => {
                out.last_mut().expect("never empty").push(cur.take().unwrap_or(0) as i32);
                out.push(Vec::new());
            }
            _ => {}
        }
    }
    let only = out.len() == 1;
    let last = out.last_mut().expect("never empty");
    if let Some(v) = cur {
        last.push(v as i32);
    } else if !last.is_empty() || only {
        last.push(0);
    }
    if out.len() > 1 && out.last().is_some_and(|g| g.is_empty()) {
        out.pop();
    }
    out
}

/// The colour after 38, 48 or 58: `5;n` or `2;r;g;b`. With sub-parameters
/// (`colon`), `2` may carry a colour space id first: `2:id:r:g:b`.
fn ext_color(p: &[i32], colon: bool) -> Option<u16> {
    let byte = |v: i32| (v & 0xFF) as u8;
    match p.first() {
        Some(5) if p.len() >= 2 => Some(cspec_idx(byte(p[1]))),
        Some(2) if colon && p.len() >= 5 => {
            let rgb = &p[p.len() - 3..];
            Some(cspec_rgb(byte(rgb[0]), byte(rgb[1]), byte(rgb[2])))
        }
        Some(2) if p.len() >= 4 => Some(cspec_rgb(byte(p[1]), byte(p[2]), byte(p[3]))),
        _ => None,
    }
}

/// Hex text to bytes; `None` when it is not hex.
fn unhex(hex: &[u8]) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    hex.chunks(2)
        .map(|p| std::str::from_utf8(p).ok().and_then(|t| u8::from_str_radix(t, 16).ok()))
        .collect()
}

/// Leading decimal number like C `atoi` (sign allowed, stops at the first non-digit).
fn atoi(s: &[u8]) -> i32 {
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_whitespace() {
        i += 1;
    }
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut v: i64 = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        v = (v * 10 + (s[i] - b'0') as i64).min(i32::MAX as i64);
        i += 1;
    }
    (if neg { -v } else { v }) as i32
}

/// DEC Special Graphics, as in the VT510 manual.
fn map_acs(ch: u32) -> u32 {
    match ch as u8 {
        b'j' => 0x2518,
        b'k' => 0x2510,
        b'l' => 0x250C,
        b'm' => 0x2514,
        b'n' => 0x253C,
        b'q' => 0x2500,
        b't' => 0x251C,
        b'u' => 0x2524,
        b'v' => 0x2534,
        b'w' => 0x252C,
        b'x' => 0x2502,
        b'a' => 0x2592,
        b'_' => b' ' as u32,
        b'`' => 0x25C6,
        // HT, FF, CR, LF, NL and VT as small letters.
        b'b' => 0x2409,
        b'c' => 0x240C,
        b'd' => 0x240D,
        b'e' => 0x240A,
        b'h' => 0x2424,
        b'i' => 0x240B,
        b'f' => 0xB0,
        b'g' => 0xB1,
        // Scan lines 1, 3, 7 and 9. `q` is the one in the middle.
        b'o' => 0x23BA,
        b'p' => 0x23BB,
        b'r' => 0x23BC,
        b's' => 0x23BD,
        b'y' => 0x2264,
        b'z' => 0x2265,
        b'{' => 0x3C0,
        b'|' => 0x2260,
        b'}' => 0xA3,
        b'~' => 0xB7,
        _ => ch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &Term, r: usize) -> String {
        t.grid[r][..t.cols]
            .iter()
            .map(|c| char::from_u32(c.ch).unwrap_or('?'))
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn prints_wraps_and_scrolls_into_the_scrollback() {
        let mut t = Term::new(5, 2);
        t.feed(b"abcdefg\r\nxy");
        assert_eq!(t.sb_count(), 1);
        assert_eq!(text(&t, 0), "fg");
        assert_eq!(text(&t, 1), "xy");
        assert!(t.vrow(0).unwrap().wrapped);
    }

    #[test]
    fn el0_in_pending_wrap_keeps_the_last_character() {
        let mut t = Term::new(5, 2);
        t.feed(b"abcde");
        assert!(t.wrap_pending);
        t.feed(b"\x1b[K");
        assert_eq!(text(&t, 0), "abcde");
        t.feed(b"\x1b[1K");
        assert_eq!(text(&t, 0), "");
        // ED and ECH follow STD-070: they erase the last column.
        for erase in ["\x1b[J", "\x1b[1X"] {
            t.feed(b"\r\x1b[2Kabcde");
            t.feed(erase.as_bytes());
            assert_eq!(text(&t, 0), "abcd", "{erase:?}");
        }
    }

    #[test]
    fn colours_and_attributes() {
        let mut t = Term::new(10, 2);
        t.feed(b"\x1b[1;31mA\x1b[38;5;200mB\x1b[48;2;255;0;0mC\x1b[0mD");
        assert_eq!(t.grid[0][0].fg, cspec_idx(1));
        assert_eq!(t.grid[0][0].attr, ATTR_BOLD);
        assert_eq!(t.grid[0][1].fg, cspec_idx(200));
        assert_eq!(t.grid[0][2].bg, cspec_rgb(255, 0, 0));
        assert_eq!(t.grid[0][3], Cell { ch: 'D' as u32, ..Cell::BLANK });
    }

    #[test]
    fn text_styles_and_sub_parameters() {
        let mut t = Term::new(10, 1);
        t.feed(b"\x1b[2;3;9;53mA\x1b[22;23;29;55;4:3mB\x1b[4:0;21mC\x1b[24;8mD");
        assert_eq!(t.grid[0][0].attr, ATTR_DIM | ATTR_ITALIC | ATTR_STRIKE | ATTR_OVERLINE);
        assert_eq!(t.grid[0][1].attr, ATTR_ULINE | ATTR_ULINE_CURLY);
        assert_eq!(t.grid[0][2].attr, ATTR_ULINE | ATTR_ULINE_DOUBLE);
        assert_eq!(t.grid[0][3].attr, ATTR_INVIS);
        // Colon colours, with and without a colour space id; 58 is skipped whole.
        t.feed(b"\x1b[0;38:2::1:2:3;48:5:9mE\x1b[38:2:4:5:6;58;5;7;1mF");
        assert_eq!((t.grid[0][4].fg, t.grid[0][4].bg), (cspec_rgb(1, 2, 3), cspec_idx(9)));
        assert_eq!((t.grid[0][5].fg, t.grid[0][5].attr), (cspec_rgb(4, 5, 6), ATTR_BOLD));
        // `4;3` is underline then italic, not a curly underline.
        t.feed(b"\x1b[0;4;3mG");
        assert_eq!(t.grid[0][6].attr, ATTR_ULINE | ATTR_ITALIC);
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let mut t = Term::new(5, 2);
        t.feed("a中b文".as_bytes());
        assert_eq!(t.grid[0][1].ch, 0x4E2D);
        assert_eq!(t.grid[0][1].attr, ATTR_WIDE);
        assert_eq!(t.grid[0][2].attr, ATTR_SPACER);
        // 文 does not fit in the last column, so it wraps.
        assert_eq!(text(&t, 0), "a中 b");
        assert_eq!(t.grid[1][0].ch, 0x6587);
        assert_eq!((t.cx, t.cy), (2, 1));
        // Writing over one half blanks the other.
        t.feed(b"\x1b[1;3Hx");
        assert_eq!((t.grid[0][1].ch, t.grid[0][1].attr), (b' ' as u32, 0));
        // Zero-width characters take no cell.
        t.feed("\x1b[2;1H\u{200d}\u{fe0f}".as_bytes());
        assert_eq!(t.grid[1][0].ch, 0x6587);
    }

    #[test]
    fn osc133_blocks_track_commands_and_exit_codes() {
        let mut t = Term::new(40, 6);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls -l\r\n\x1b]133;C\x07out\r\n\x1b]133;D;2\x07");
        t.feed(b"\x1b]133;A\x07$ ");
        let b = t.latest_finished().unwrap();
        assert_eq!((b.exit_code, b.preview.as_str(), b.state), (2, "ls -l", CmdState::Done));
        assert_eq!(t.cmds.len(), 2);
    }

    #[test]
    fn alternate_screen_restores_the_main_screen() {
        let mut t = Term::new(10, 3);
        t.feed(b"main\x1b[?1049hALT\x1b[?1049l");
        assert_eq!(text(&t, 0), "main");
        assert_eq!((t.cx, t.cy), (4, 0));
        assert!(t.alt_changed);
    }

    #[test]
    fn the_alternate_screen_size_applies_before_the_next_query() {
        let mut t = Term::new(53, 12);
        t.screen_sizes = Some([(53, 12), (53, 14)]);
        t.feed(b"\x1b[?1049h\x1b[9999;9999H\x1b[6n");
        assert_eq!(t.replies, b"\x1b[14;53R");
        t.feed(b"\x1b[?1049l");
        assert_eq!((t.cols, t.rows), (53, 12));
    }

    #[test]
    fn sixel_pictures_become_cell_tiles() {
        let mut t = Term::new(10, 5);
        t.cell = (2, 2);
        t.feed(b"\x1bPq\"1;1;4;6#1;2;100;0;0!4~\x1b\\");
        let tiles: Vec<bool> = (0..3).map(|r| t.grid[r][1].img != 0).collect();
        assert_eq!(tiles, vec![true; 3]);
        assert_eq!(t.grid[0][2].img, 0);
        assert_eq!((t.cx, t.cy), (0, 3));
        assert_eq!(t.gfx.tiles[&t.grid[0][0].img].px[0], 0xFFFF_0000);
        // Text over a cell replaces its piece of the picture.
        t.feed(b"\x1b[1;1Hx");
        assert_eq!((t.grid[0][0].img, t.grid[0][1].img != 0), (0, true));
        t.feed(b"\x1b[?1;1;0S\x1b[?2;1;0S");
        assert_eq!(t.replies, b"\x1b[?1;0;256S\x1b[?2;0;20;10S");
    }

    #[test]
    fn replies_to_status_and_attribute_queries() {
        let mut t = Term::new(10, 3);
        t.feed(b"ab\x1b[6n\x1b[c\x1b[>c");
        assert_eq!(t.replies, b"\x1b[1;3R\x1b[?62;4;22c\x1b[>0;10;1c");
    }

    #[test]
    fn replies_to_size_colour_and_version_queries() {
        let mut t = Term::new(53, 12);
        t.cell = (6, 12);
        t.feed(b"\x1b[14t\x1b[16t\x1b[18t\x1b[22t");
        let px = b"\x1b[4;144;318t"; // 12 rows of 12 px; not-a-panel-dimension
        assert_eq!(t.replies, [&px[..], b"\x1b[6;12;6t\x1b[8;12;53t"].concat());
        t.replies.clear();
        t.colors.fg = [0xeb, 0xf3, 0xff];
        t.colors.ansi[1] = [1, 2, 3];
        t.feed(b"\x1b]10;?\x1b\\\x1b]4;1;?;300;?\x07");
        assert_eq!(
            String::from_utf8_lossy(&t.replies),
            "\x1b]10;rgb:ebeb/f3f3/ffff\x1b\\\x1b]4;1;rgb:0101/0202/0303\x07"
        );
        t.replies.clear();
        t.feed(b"\x1b[>q\x1bP+q726762;544e\x1b\\");
        assert_eq!(
            String::from_utf8_lossy(&t.replies),
            format!(
                "\x1bP>|cz-term({})\x1b\\\x1bP1+r726762=382F382F38\x1b\\\x1bP0+r544e\x1b\\",
                crate::VERSION_NUM
            )
        );
    }

    #[test]
    fn insert_and_delete_characters() {
        let mut t = Term::new(6, 1);
        t.feed(b"abcdef\x1b[1G\x1b[2@");
        assert_eq!(text(&t, 0), "  abcd");
        t.feed(b"\x1b[1G\x1b[3P");
        assert_eq!(text(&t, 0), "bcd");
    }

    #[test]
    fn line_drawing_and_marks() {
        let mut t = Term::new(6, 1);
        t.feed(b"\x1b(0qx\x1b(Be\xcc\x81!");
        let row: Vec<u32> = t.grid[0][..4].iter().map(|c| c.ch).collect();
        assert_eq!(row, vec![0x2500, 0x2502, 'e' as u32, '!' as u32]);
    }

    #[test]
    fn device_control_strings_are_skipped() {
        let mut t = Term::new(10, 1);
        t.feed(b"a\x1bPz#0;2;0;0;0~~\x1b\\b\x1b^private\x1b\\c");
        assert_eq!(text(&t, 0), "abc");
        // An ESC that is not ST ends the string and starts a new sequence.
        t.feed(b"\x1bPzjunk\x1b[1;5Hd");
        assert_eq!(text(&t, 0), "abc d");
    }

    #[test]
    fn params_split_on_separators() {
        assert_eq!(parse_params(b"1;;3"), vec![1, 0, 3]);
        assert_eq!(parse_params(b"1;"), vec![1]);
        assert_eq!(parse_params(b";"), vec![0]);
        assert_eq!(parse_params(b"38:2:1:2:3"), vec![38, 2, 1, 2, 3]);
        assert_eq!(parse_params(b"99999999999"), vec![i32::MAX]);
    }

    /// Six sessions with a full scrollback each are 16 MB, so it must not take twice the room.
    #[test]
    fn a_resize_does_not_double_the_scrollback() {
        for before in [100, 1500, SB_CAP] {
            let mut t = Term::new(80, 24);
            t.feed(format!("{}\r\n", "x".repeat(70)).repeat(before).as_bytes());
            for cols in [45, 80, 30, 2, 80] {
                t.resize(cols, 24);
                let room = t.sb.capacity();
                assert!(room <= SB_CAP + MAX_ROWS && t.sb.len() <= SB_CAP, "{room} at {cols}");
            }
            t.feed("y\r\n".repeat(SB_CAP * 2).as_bytes());
            assert!(t.sb.capacity() <= SB_CAP + MAX_ROWS);
        }
    }

    /// xterm adds the combining marks too (`xtermCheckRect`).
    #[cfg(feature = "test-queries")]
    #[test]
    fn the_checksum_counts_the_marks() {
        let mut t = Term::new(10, 1);
        t.feed("e\u{301}\x1b[1;1;1;1;1;1*y".as_bytes());
        let sum = (0x65u16 + 0x301).wrapping_neg();
        assert_eq!(String::from_utf8_lossy(&t.replies), format!("\x1bP1!~{sum:04X}\x1b\\"));
    }

    /// xterm (`ScrnWriteText`) and VTE (`cleanup_fragments`) put a space in the half that is
    /// left, and keep its style.
    #[test]
    fn half_a_wide_character_leaves_a_space_with_its_style() {
        for (op, blank) in [("\x1b[1;1Hx", 1), ("\x1b[1;2Hx", 0), ("\x1b[1;2H\x1b[K", 0)] {
            let mut t = Term::new(6, 1);
            t.feed(format!("\x1b[4;7;31;44m中\x1b[m{op}").as_bytes());
            let c = t.grid[0][blank];
            let style = (ATTR_ULINE | ATTR_REV, cspec_idx(1), cspec_idx(4));
            assert_eq!((c.ch, (c.attr, c.fg, c.bg)), (b' ' as u32, style), "{op:?}");
        }
    }

    /// Random bytes, sizes and resizes must never panic.
    #[test]
    fn random_input_never_panics() {
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let pieces: [&[u8]; 12] = [
            b"\x1b[",
            b"\x1b]133;",
            b"\x1b[?1049h",
            b"\x1b[?1049l",
            b";",
            b"\r\n",
            b"\x1b(0",
            b"\x1bP",
            b"\x1b\\",
            b"\xe2\x94",
            b"\x1b[3J",
            b"\x07",
        ];
        for round in 0..300 {
            let mut t = Term::new(1 + (next() % 80) as usize, 1 + (next() % 24) as usize);
            for _ in 0..200 {
                let r = next();
                if r % 5 == 0 {
                    t.feed(pieces[(r >> 8) as usize % pieces.len()]);
                } else {
                    let bytes: Vec<u8> = (0..(r % 24)).map(|_| next() as u8).collect();
                    t.feed(&bytes);
                }
                if r % 97 == 0 {
                    t.resize(1 + (next() % 80) as usize, 1 + (next() % 24) as usize);
                }
            }
            let _ = (round, t.total_vrows());
            for v in 0..t.total_vrows() {
                assert!(t.vrow(v).is_some());
            }
        }
    }
}
