//! Reads a `Term` as text, for assertions and their messages.

use crate::term::{
    Cell, Term, ATTR_BOLD, ATTR_DIM, ATTR_INVIS, ATTR_ITALIC, ATTR_OVERLINE, ATTR_REV, ATTR_SPACER,
    ATTR_STRIKE, ATTR_ULINE, ATTR_WIDE, CSPEC_DEF_BG,
};

/// The characters of a row without the blanks at its end. The right half of a wide
/// character is left out.
pub fn text(t: &Term, r: usize) -> String {
    let cells = t.grid[r][..t.cols].iter().filter(|c| c.attr & ATTR_SPACER == 0);
    let s: String = cells.map(|c| char::from_u32(c.ch).unwrap_or('\u{FFFD}')).collect();
    s.trim_end().to_string()
}

pub fn ch(t: &Term, r: usize, c: usize) -> char {
    char::from_u32(t.grid[r][c].ch).unwrap_or('\u{FFFD}')
}

/// Whether a cell is what an erase leaves (ECMA-48 8.3.39, xterm BCE): a space with the
/// background `bg` and no attribute. The foreground of a blank cannot be seen, so it is free.
pub fn erased(cell: &Cell, bg: u16) -> bool {
    cell.ch == ' ' as u32 && cell.bg == bg && cell.attr == 0 && cell.img == 0
}

/// Cells `from..to` of a row are erased, on the default background.
pub fn blank(t: &Term, r: usize, from: usize, to: usize) -> bool {
    t.grid[r][from..to].iter().all(|c| erased(c, CSPEC_DEF_BG))
}

/// The cursor: column, row, and whether the next character wraps first.
pub fn cursor(t: &Term) -> (usize, usize, bool) {
    (t.cx, t.cy, t.wrap_pending())
}

/// Every half of a wide character has its other half beside it, on the screen and in the
/// scrollback.
pub fn wide_pairs(t: &Term) -> Result<(), String> {
    for r in 0..t.total_vrows() {
        let row = t.vrow(r).ok_or(format!("no row {r}"))?.cells;
        for (c, cell) in row.iter().enumerate() {
            let next = row.get(c + 1).is_some_and(|n| n.attr & ATTR_SPACER != 0);
            let prev = c > 0 && row[c - 1].attr & ATTR_WIDE != 0;
            if cell.attr & ATTR_WIDE != 0 && !next {
                return Err(format!("row {r} col {c}: left half without its right half"));
            }
            if cell.attr & ATTR_SPACER != 0 && !prev {
                return Err(format!("row {r} col {c}: right half without its left half"));
            }
        }
    }
    Ok(())
}

/// The screen as text: the size and cursor (`+` when a wrap is pending), then the rows
/// that hold something, `\` for a soft-wrapped one, each with its runs of styled cells.
pub fn snapshot(t: &Term) -> String {
    let (x, y, pending) = cursor(t);
    let mut out = format!("{}x{} @{x},{y}{}\n", t.cols, t.rows, if pending { "+" } else { "" });
    for r in 0..t.rows {
        let wrapped = t.row_wrapped[r] && !t.in_alt;
        let runs = styles(&t.grid[r][..t.cols]);
        let line = text(t, r);
        if line.is_empty() && runs.is_empty() && !wrapped {
            continue;
        }
        out += &format!("{r:>2} |{line}|{}{runs}\n", if wrapped { "\\" } else { "" });
    }
    out
}

fn styles(row: &[Cell]) -> String {
    let style = |c: &Cell| {
        // The colour of a blank's text cannot be seen.
        let fg = if c.ch == ' ' as u32 { Cell::BLANK.fg } else { c.fg };
        (fg, c.bg, c.attr, c.img != 0)
    };
    let mut out = String::new();
    let mut at = 0;
    while at < row.len() {
        let s = style(&row[at]);
        let end = at + row[at..].iter().take_while(|c| style(c) == s).count();
        if s != style(&Cell::BLANK) {
            let flags = [
                (ATTR_BOLD, 'b'),
                (ATTR_DIM, 'd'),
                (ATTR_ITALIC, 'i'),
                (ATTR_ULINE, 'u'),
                (ATTR_REV, 'r'),
                (ATTR_STRIKE, 's'),
                (ATTR_OVERLINE, 'o'),
                (ATTR_INVIS, 'h'),
                (ATTR_WIDE, '<'),
                (ATTR_SPACER, '>'),
            ];
            let flags: String =
                flags.iter().filter(|(bit, _)| s.2 & bit != 0).map(|(_, f)| *f).collect();
            out += &format!(" {at}..{end}:{:x}/{:x}{flags}", s.0, s.1);
        }
        at = end;
    }
    out
}
