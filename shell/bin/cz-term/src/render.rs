//! Drawing into a 320x170 RGB565 frame: cells, the bars and soft keys, Quick Help,
//! DECK views, and the `ov` overlay.

use crate::deck::{logical_line, Deck, Mode, HELP_KEYS, HELP_SOFTKEYS, HELP_TABS, HELP_TOGGLES};
use crate::fonts::{PROFONT_6X11, PROFONT_6X12, PROFONT_7X15};
use crate::gfx::Tile;
use crate::glyphs::{Fallback, Mask};
use crate::prefs::{calc_geom, Font, Geom, Prefs, BOT_BAR_H, LCD_H, LCD_W, TOP_BAR_H};
use crate::sessions::{path_tail, Picker, Row, State, PICKER_ROWS};
use crate::term::{
    Cell, CmdState, Term, ATTR_BOLD, ATTR_DIM, ATTR_INVIS, ATTR_ITALIC, ATTR_OVERLINE, ATTR_REV,
    ATTR_SPACER, ATTR_STRIKE, ATTR_ULINE, ATTR_ULINE_CURLY, ATTR_ULINE_DOTTED, ATTR_ULINE_DOUBLE,
    ATTR_WIDE, MARK_OUTPUT, MARK_PROMPT,
};
use crate::theme::{rgb565, Theme};
use crate::uifont::{FONT3X6, UI_FONT5X7};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const SOFTKEY_X: [i32; 5] = [48, 104, 160, 216, 272];

pub type PhoneQr = Result<qrcodegen::QrCode, &'static str>;

pub fn phone_qr(value: &str) -> PhoneQr {
    use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};

    const TOO_LONG: &str = "Too long for 1.9\" QR - copy via Web KVM";
    if value.len() > 90 {
        return Err(TOO_LONG);
    }
    if value.is_empty() || !value.bytes().all(|b| (32..=126).contains(&b)) {
        return Err("Use printable ASCII or copy via Web KVM");
    }
    // 90 alphanumeric characters can fit but byte mode tops out at 78.
    // Disable ECC boosting to keep the result at level L.
    QrCode::encode_segments_advanced(
        &QrSegment::make_segments(value),
        QrCodeEcc::Low,
        Version::MIN,
        Version::new(4),
        None,
        false,
    )
    .map_err(|_| TOO_LONG)
}

pub struct Canvas {
    pub buf: Vec<u16>,
    glyphs: Fallback,
}

impl Default for Canvas {
    fn default() -> Self {
        Canvas { buf: vec![0; LCD_W * LCD_H], glyphs: Fallback::default() }
    }
}

impl Canvas {
    pub fn set(&mut self, x: i32, y: i32, col: u16) {
        if x >= 0 && y >= 0 && (x as usize) < LCD_W && (y as usize) < LCD_H {
            self.buf[y as usize * LCD_W + x as usize] = col;
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, col: u16) {
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(LCD_W as i32), (y + h).min(LCD_H as i32));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        for r in y0..y1 {
            let base = r as usize * LCD_W;
            self.buf[base + x0 as usize..base + x1 as usize].fill(col);
        }
    }

    fn draw_rect(&mut self, x: i32, y: i32, w: i32, h: i32, col: u16) {
        self.fill_rect(x, y, w, 1, col);
        self.fill_rect(x, y + h - 1, w, 1, col);
        self.fill_rect(x, y, 1, h, col);
        self.fill_rect(x + w - 1, y, 1, h, col);
    }

    /// Chrome text, at most `cols` columns of 6 px. ASCII is in the 5x7 font, and the rest has
    /// the grid's fallback glyphs, two columns wide where it is so in the grid.
    fn ui_str_clip(&mut self, mut x: i32, y: i32, s: &str, cols: usize, col: u16) {
        const CW: usize = 6;
        const CH: usize = 12;
        // Both fonts on one baseline: the row after the 7 of the small one, and row 10 of a cell.
        let cell_y = y - 3;
        let mut base = None;
        for c in ui_label(s, cols).chars() {
            let cells = c.width().unwrap_or(0);
            let w = (cells * CW) as i32;
            if cells == 0 {
                // A combining mark goes over the character before it.
                if let Some((px, span)) = base.filter(|_| !is_invisible(c as u32)) {
                    if let Some(m) = self.glyphs.get(c as u32, CW, CH, span) {
                        self.draw_mask(px, cell_y, &m, (span * CW) as i32, col, 0);
                    }
                }
                continue;
            }
            // The small font leaves its last column empty.
            let small = matches!(c, ' '..='~');
            if x + w - small as i32 > LCD_W as i32 {
                break;
            }
            if small {
                let g = &UI_FONT5X7[c as usize - 32];
                for (cx, bits) in g.iter().enumerate() {
                    for cy in 0..7 {
                        if (bits >> cy) & 1 != 0 {
                            self.set(x + cx as i32, y + cy, col);
                        }
                    }
                }
            } else {
                match self.glyphs.get(c as u32, CW, CH, cells) {
                    Some(m) => self.draw_mask(x, cell_y, &m, w, col, 0),
                    // No font has it: an empty box, as in the grid.
                    None => self.draw_rect(x, y, w - 1, 7, col),
                }
            }
            base = Some((x, cells));
            x += w;
        }
    }

    fn ui_str(&mut self, x: i32, y: i32, s: &str, col: u16) {
        self.ui_str_clip(x, y, s, 64, col);
    }

    pub fn to_ppm(&self) -> Vec<u8> {
        let mut out = format!("P6\n{LCD_W} {LCD_H}\n255\n").into_bytes();
        for &p in &self.buf {
            let (r, g, b) = rgb_of(p);
            out.extend_from_slice(&[r, g, b]);
        }
        out
    }

    /// `count` cells of a row from pixel (`x0`, `py`); cells past the end of `cells`
    /// are blank. A double-width character draws over its spacer; a half whose other
    /// half is gone (or off the view) draws as a blank. The combining marks and the sixel
    /// tiles, which go over their cells, are in `t`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_row(
        &mut self,
        x0: i32,
        py: i32,
        font: Font,
        th: Theme,
        cells: &[Cell],
        count: usize,
        cursor: Option<usize>,
        t: Option<&Term>,
    ) {
        self.draw_row_text(x0, py, font, th, cells, count, cursor, t);
        let Some(gfx) = t.map(|t| &t.gfx).filter(|g| !g.tiles.is_empty()) else { return };
        let s = font.spec();
        for (c, cell) in cells.iter().take(count).enumerate() {
            if let Some(tile) = gfx.tiles.get(&cell.img).filter(|_| cell.img != 0) {
                self.draw_tile(x0 + (c * s.cw) as i32, py, (s.cw as i32, s.ch as i32), tile);
            }
        }
    }

    /// A sixel tile over a cell, cut to the cell if the font changed since.
    fn draw_tile(&mut self, px: i32, py: i32, (cw, ch): (i32, i32), tile: &Tile) {
        let (tw, th) = (tile.w as i32, tile.h as i32);
        for y in 0..th.min(ch) {
            for x in 0..tw.min(cw) {
                let p = tile.px[(y * tw + x) as usize];
                if p >> 24 != 0 {
                    self.set(px + x, py + y, rgb565((p >> 16) as u8, (p >> 8) as u8, p as u8));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_row_text(
        &mut self,
        x0: i32,
        py: i32,
        font: Font,
        th: Theme,
        cells: &[Cell],
        count: usize,
        cursor: Option<usize>,
        t: Option<&Term>,
    ) {
        let cw = font.spec().cw as i32;
        let mut c = 0;
        while c < count {
            let cell = cells.get(c).copied().unwrap_or(Cell::BLANK);
            let x = x0 + c as i32 * cw;
            if cell.attr & ATTR_SPACER != 0 {
                let blank = Cell { ch: b' ' as u32, attr: cell.attr & !ATTR_SPACER, ..cell };
                self.draw_cell(x, py, font, th, &blank, &[], cursor == Some(c), 1);
                c += 1;
                continue;
            }
            let pair = cell.attr & ATTR_WIDE != 0
                && c + 1 < count
                && cells.get(c + 1).is_some_and(|n| n.attr & ATTR_SPACER != 0);
            let span = if pair { 2 } else { 1 };
            let on_cursor = cursor == Some(c) || (pair && cursor == Some(c + 1));
            let marks = t.map_or(&[][..], |t| t.marks.get(cell.comb));
            self.draw_cell(x, py, font, th, &cell, marks, on_cursor, span);
            c += span as usize;
        }
    }

    /// One cell at pixel (`px`, `py`), `span` cells wide (2 for a double-width pair), with
    /// its combining marks.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_cell(
        &mut self,
        px: i32,
        py: i32,
        font: Font,
        th: Theme,
        c: &Cell,
        marks: &[u32],
        cursor: bool,
        span: i32,
    ) {
        let s = font.spec();
        let (cw, ch) = (s.cw as i32, s.ch as i32);
        let bold = c.attr & ATTR_BOLD != 0;
        let mut fg = th.resolve(c.fg, false, bold);
        let mut bg = th.resolve(c.bg, true, false);
        if c.attr & ATTR_REV != 0 {
            std::mem::swap(&mut fg, &mut bg);
        }
        if c.attr & ATTR_DIM != 0 {
            fg = mix565(fg, bg, 160);
        }
        if cursor {
            fg = th.cursor_fg();
            bg = th.cursor_bg();
        }
        self.fill_rect(px, py, cw * span, ch, bg);
        if c.attr & ATTR_INVIS != 0 {
            return;
        }
        // Italic leans the top half of a bitmap glyph one pixel to the right.
        let lean = |ry: i32| if c.attr & ATTR_ITALIC != 0 && ry < ch / 2 { 1 } else { 0 };
        let cp = c.ch;
        let glyph_rows: Option<&[u8]> = match (font, cp) {
            (Font::Dense, 0x20..=0x7E) => Some(&FONT3X6[(cp - 0x20) as usize][..]),
            (Font::Dense, _) => None,
            (Font::Pf12, 0x20..=0x7E | 0xA0..=0xFF) => {
                Some(&PROFONT_6X12[(cp - 0x20) as usize][..])
            }
            (Font::Pf15, 0x20..=0x7E | 0xA0..=0xFF) => {
                Some(&PROFONT_7X15[(cp - 0x20) as usize][..])
            }
            (Font::Pf11, 0x20..=0x7E | 0xA0..=0xFF) => {
                Some(&PROFONT_6X11[(cp - 0x20) as usize][..])
            }
            _ => None,
        };
        if let Some(rows) = glyph_rows {
            let gw = if font == Font::Dense { 3 } else { cw };
            for (ry, bits) in rows.iter().enumerate() {
                let dx = lean(ry as i32);
                for rx in 0..gw {
                    if bits & (1 << (gw - 1 - rx)) != 0 {
                        self.set(px + rx + dx, py + ry as i32, fg);
                    }
                }
            }
        } else if (0x2500..=0x257F).contains(&cp) {
            let (hl, hr, vu, vd) = match cp {
                0x2500 | 0x2501 | 0x254C | 0x2550 => (true, true, false, false),
                0x2502 | 0x2503 | 0x254E | 0x2551 => (false, false, true, true),
                0x250C | 0x250F | 0x2554 | 0x256D => (false, true, false, true),
                0x2510 | 0x2513 | 0x2557 | 0x256E => (true, false, false, true),
                0x2514 | 0x2517 | 0x255A | 0x2570 => (false, true, true, false),
                0x2518 | 0x251B | 0x255D | 0x256F => (true, false, true, false),
                0x251C | 0x2523 | 0x2560 => (false, true, true, true),
                0x2524 | 0x252B | 0x2563 => (true, false, true, true),
                0x252C | 0x2533 | 0x2566 => (true, true, false, true),
                0x2534 | 0x253B | 0x2569 => (true, true, true, false),
                _ => (true, true, true, true),
            };
            let (mx, my) = (cw / 2, ch / 2);
            if hl {
                self.fill_rect(px, py + my, mx + 1, 1, fg);
            }
            if hr {
                self.fill_rect(px + mx, py + my, cw - mx, 1, fg);
            }
            if vu {
                self.fill_rect(px + mx, py, 1, my + 1, fg);
            }
            if vd {
                self.fill_rect(px + mx, py + my, 1, ch - my, fg);
            }
        } else if (0x23BA..=0x23BD).contains(&cp) {
            // Horizontal scan lines from top to bottom, which DejaVu does not have.
            let quarter = [0, 1, 3, 4][(cp - 0x23BA) as usize];
            self.fill_rect(px, py + (ch - 1) * quarter / 4, cw, 1, fg);
        } else if (0x2580..=0x259F).contains(&cp) {
            match cp {
                0x2580 => self.fill_rect(px, py, cw, ch / 2, fg),
                0x2581..=0x2588 => {
                    let h = (((cp - 0x2580) as i32 * ch + 4) / 8).max(1);
                    self.fill_rect(px, py + ch - h, cw, h, fg);
                }
                0x2589..=0x258F => {
                    let w = (((0x2590 - cp) as i32 * cw + 4) / 8).max(1);
                    self.fill_rect(px, py, w, ch, fg);
                }
                0x2590 => self.fill_rect(px + cw / 2, py, cw - cw / 2, ch, fg),
                0x2591..=0x2593 => {
                    let step = if cp == 0x2591 { 3 } else { 2 };
                    for ry in 0..ch {
                        for rx in 0..cw {
                            if (rx + ry) % step == 0 {
                                self.set(px + rx, py + ry, fg);
                            }
                        }
                    }
                }
                _ => self.fill_rect(px, py, cw, ch, fg),
            }
        } else if (0x2800..=0x28FF).contains(&cp) {
            let br = (cp - 0x2800) as u8;
            let (x0, x1) = (cw / 4, (cw * 3) / 4);
            let dy = [ch / 8, (ch * 3) / 8, (ch * 5) / 8, (ch * 7) / 8];
            for (row, &y) in dy.iter().take(3).enumerate() {
                if br & (1 << row) != 0 {
                    self.set(px + x0, py + y, fg);
                }
                if br & (1 << (row + 3)) != 0 {
                    self.set(px + x1, py + y, fg);
                }
            }
            if br & 0x40 != 0 {
                self.set(px + x0, py + dy[3], fg);
            }
            if br & 0x80 != 0 {
                self.set(px + x1, py + dy[3], fg);
            }
        } else if cp > 0x7E {
            let cells = if c.attr & ATTR_WIDE != 0 { 2 } else { 1 };
            match self.glyphs.get(cp, cw as usize, ch as usize, cells) {
                Some(m) => self.draw_mask(px, py, &m, cw * span, fg, c.attr),
                // No font has it: an empty box, as other terminals draw.
                None => self.draw_rect(px + 1, py + 2, cw * span - 2, ch - 4, fg),
            }
        }
        for &mark in marks.iter().filter(|&&m| !is_invisible(m)) {
            // Without a glyph there is nothing to see, not even the box above.
            if let Some(m) = self.glyphs.get(mark, cw as usize, ch as usize, span as usize) {
                self.draw_mask(px, py, &m, cw * span, fg, c.attr);
            }
        }
        self.decorations(px, py, cw * span, ch, c.attr, fg);
    }

    /// A fallback glyph, blended over what is there, at most `clip_w` pixels wide.
    /// Bold thickens it by one pixel; italic leans its top half.
    fn draw_mask(&mut self, px: i32, py: i32, m: &Mask, clip_w: i32, fg: u16, attr: u16) {
        let bold = attr & ATTR_BOLD != 0;
        let italic = attr & ATTR_ITALIC != 0;
        let w = (m.w as i32).min(clip_w);
        for y in 0..m.h as i32 {
            let dx = if italic && y < m.h as i32 / 2 { 1 } else { 0 };
            let row = &m.a[y as usize * m.w..(y as usize + 1) * m.w];
            for x in 0..w {
                let mut a = row[x as usize] as u32;
                if bold && x > 0 {
                    a = a.max(row[x as usize - 1] as u32);
                }
                let (sx, sy) = (px + x + dx, py + y);
                if a == 0 || sx < px || sx >= px + clip_w {
                    continue;
                }
                if sx >= 0 && sy >= 0 && (sx as usize) < LCD_W && (sy as usize) < LCD_H {
                    let i = sy as usize * LCD_W + sx as usize;
                    self.buf[i] = mix565(fg, self.buf[i], a + (a >> 7));
                }
            }
        }
    }

    /// Underline (single, double, curly, dotted), strike-through and overline.
    fn decorations(&mut self, px: i32, py: i32, cw: i32, ch: i32, attr: u16, fg: u16) {
        if attr & ATTR_ULINE != 0 {
            if attr & ATTR_ULINE_DOUBLE != 0 {
                self.fill_rect(px, py + ch - 1, cw, 1, fg);
                self.fill_rect(px, py + ch - 3, cw, 1, fg);
            } else if attr & ATTR_ULINE_CURLY != 0 {
                // The wave follows the screen x, so it joins up across cells.
                for x in px..px + cw {
                    self.set(x, py + ch - 1 - ((x >> 1) & 1), fg);
                }
            } else if attr & ATTR_ULINE_DOTTED != 0 {
                for x in px..px + cw {
                    if x & 1 == 0 {
                        self.set(x, py + ch - 2, fg);
                    }
                }
            } else {
                self.fill_rect(px, py + ch - 2, cw - 1, 1, fg);
            }
        }
        if attr & ATTR_STRIKE != 0 {
            self.fill_rect(px, py + ch * 9 / 16, cw, 1, fg);
        }
        if attr & ATTR_OVERLINE != 0 {
            self.fill_rect(px, py, cw, 1, fg);
        }
    }

    /// The five soft keys over the bezel keys 4..8.
    pub fn softkey_bar(&mut self, th: Theme, labels: [&str; 5], active: Option<usize>, hint: &str) {
        let cp = th.chrome();
        let y0 = (LCD_H - BOT_BAR_H) as i32;
        self.fill_rect(0, y0, LCD_W as i32, BOT_BAR_H as i32, cp.bar_bg);
        self.fill_rect(0, y0, LCD_W as i32, 1, cp.border);
        self.ui_str_clip(2, y0 + 3, hint, 3, cp.accent);
        for (i, label) in labels.iter().enumerate() {
            if label.is_empty() {
                continue;
            }
            let cx = SOFTKEY_X[i];
            let bw = 50;
            let bx = cx - bw / 2;
            let act = active == Some(i);
            let bg = if act { cp.pill_act } else { cp.pill_idle };
            let brd = if act { cp.accent } else { cp.border };
            let fg = if act { th.on_active() } else { cp.text };
            self.fill_rect(bx, y0 + 2, bw, 10, bg);
            self.draw_rect(bx, y0 + 2, bw, 10, brd);
            let len = label.len().min(8) as i32;
            let tx = cx - (len * 6 - 1) / 2;
            self.ui_str_clip(tx, y0 + 3, label, 8, fg);
            self.fill_rect(cx - 1, LCD_H as i32 - 2, 2, 2, if act { cp.accent } else { cp.dim });
        }
    }

    fn top_statusbar(
        &mut self,
        t: &Term,
        prefs: &Prefs,
        d: &Deck,
        th: Theme,
        vis_rows: usize,
        clock: (u32, u32),
    ) {
        let cp = th.chrome();
        self.fill_rect(0, 0, LCD_W as i32, TOP_BAR_H as i32, cp.bar_bg);
        self.fill_rect(0, TOP_BAR_H as i32 - 1, LCD_W as i32, 1, cp.border);
        let is_deck = d.mode == Mode::Deck;
        let badge_bg = if is_deck { cp.pill_act } else { cp.pill_idle };
        let badge_fg = if is_deck { th.on_active() } else { cp.accent };
        self.fill_rect(2, 1, 28, 9, badge_bg);
        if !is_deck {
            self.draw_rect(2, 1, 28, 9, cp.border);
        }
        self.ui_str(4, 2, if is_deck { "DECK" } else { "TERM" }, badge_fg);

        let spec = prefs.font.spec();
        let clip = |s: &str, n: usize| s.chars().take(n).collect::<String>();
        let mut mid_col = cp.text;
        let mid = if is_deck {
            match d.focused_cmd(t).filter(|b| b.has_output) {
                Some(fc) => {
                    if fc.state == CmdState::Done {
                        mid_col = if fc.exit_code == 0 { cp.ok } else { cp.err };
                    }
                    let pv = if fc.preview.is_empty() { "cmd" } else { &fc.preview };
                    if d.unwrap {
                        format!("#{}[{}] x+{} {}", fc.id, fc.exit_code, d.pan_x, clip(pv, 14))
                    } else {
                        format!(
                            "#{}[{}{}] -{}L {}",
                            fc.id,
                            if fc.exit_code == 0 { "ok:" } else { "er:" },
                            fc.exit_code,
                            d.scroll_off,
                            clip(pv, 15)
                        )
                    }
                }
                None => format!(
                    "Scroll -{}/{} {}",
                    d.scroll_off,
                    t.sb_count(),
                    if d.unwrap { "PAN" } else { "WRP" }
                ),
            }
        } else if let Some(last) = t.latest_finished() {
            mid_col = if last.exit_code == 0 { cp.ok } else { cp.err };
            let pv =
                if !last.preview.is_empty() { last.preview.as_str() } else { t.title.as_str() };
            format!(
                "{}x{} #{}:{}{} {}",
                spec.cols,
                vis_rows,
                last.id,
                if last.exit_code == 0 { "ok" } else { "E" },
                last.exit_code,
                clip(pv, 12)
            )
        } else {
            format!(
                "{} {}x{} {}",
                spec.short_name,
                spec.cols,
                vis_rows,
                if t.title.is_empty() { "zsh" } else { &t.title }
            )
        };
        self.ui_str_clip(33, 2, &clip(&mid, 63), 33, mid_col);

        let right = match d.battery {
            Some(b) => {
                format!("{}{}% {:02}:{:02}", if d.charging { "+" } else { "" }, b, clock.0, clock.1)
            }
            None => format!("{:02}:{:02}", clock.0, clock.1),
        };
        let rx = LCD_W as i32 - right.len() as i32 * 6 - 2;
        let low = matches!(d.battery, Some(b) if b <= 15) && !d.charging;
        if is_deck {
            self.ui_str(LCD_W as i32 - 76, 2, "S Save Block", cp.accent);
        } else {
            self.ui_str(rx, 2, &right, if low { cp.err } else { cp.dim });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn cmd_gutter(
        &mut self,
        py: i32,
        ch: i32,
        font: Font,
        th: Theme,
        t: &Term,
        marks: u8,
        cmd_id: i16,
    ) {
        if cmd_id <= 0 && marks == 0 {
            return;
        }
        let cp = th.chrome();
        let blk = t.cmd_by_id(cmd_id as i32);
        let marked = marks & (MARK_PROMPT | MARK_OUTPUT) != 0;
        if blk.is_none() && !marked {
            return;
        }
        let mut col = cp.accent;
        if let Some(b) = blk {
            if b.state == CmdState::Done {
                col = if b.exit_code == 0 { cp.ok } else { cp.err };
            } else if b.state == CmdState::Prompt && !b.has_output {
                col = cp.dim;
            }
        }
        // In the 80-column font the bar goes on the spare right column, so column 0
        // stays readable.
        let dense = font == Font::Dense;
        let gx = if dense { LCD_W as i32 - 1 } else { 0 };
        let gw = if dense {
            1
        } else if marked {
            2
        } else {
            1
        };
        if marked || blk.is_some_and(|b| b.has_output) {
            self.fill_rect(gx, py, gw, ch, col);
        }
    }

    pub fn save_footer(&mut self, message: &str, th: Theme) {
        let y = (LCD_H - BOT_BAR_H) as i32;
        self.fill_rect(0, y, LCD_W as i32, BOT_BAR_H as i32, th.chrome().bar_bg);
        self.ui_str(6, y + 3, message, th.chrome().accent);
    }

    pub fn qr_modal(&mut self, qr: &PhoneQr, th: Theme) {
        self.buf.fill(th.bg());
        let code = match qr {
            Ok(code) => code,
            Err(reason) => {
                self.ui_str(14, 72, reason, th.chrome().text);
                self.ui_str(14, 88, "Esc Back", th.chrome().accent);
                return;
            }
        };
        let side = LCD_H as i32;
        let left = (LCD_W as i32 - side) / 2;
        let n = code.size();
        let scale = side / (n + 8); // Four white modules on each edge.
        let margin = (side - n * scale) / 2;
        self.fill_rect(left, 0, side, side, u16::MAX);
        for y in 0..n {
            for x in 0..n {
                if code.get_module(x, y) {
                    self.fill_rect(left + margin + x * scale, margin + y * scale, scale, scale, 0);
                }
            }
        }
        self.ui_str(6, 80, "Phone scan", th.chrome().text);
        self.ui_str(left + side + 10, 80, "Esc Back", th.chrome().accent);
    }

    pub fn recent_modal(&mut self, recent: &cz_hub::recent::Recent, th: Theme) {
        let cp = th.chrome();
        self.fill_rect(0, 0, LCD_W as i32, LCD_H as i32, th.bg());
        self.ui_str(6, 5, &format!("Recent values   < {} >", recent.filter()), cp.accent);
        if recent.value().is_none() {
            self.ui_str(6, 32, "No recent values", cp.text);
        }
        for (i, item) in recent.rows().enumerate() {
            let y = 19 + i as i32 * 22;
            let selected = i == recent.index();
            let bg = if selected { cp.pill_act } else { cp.panel };
            let fg = if selected { th.on_active() } else { cp.text };
            self.fill_rect(4, y, LCD_W as i32 - 8, 20, bg);
            self.ui_str(8, y + 6, item.kind.wire_name(), fg);
            self.ui_str_clip(52, y + 6, &item.value, 43, fg);
        }
        self.ui_str(6, 157, "<> Type    Q Show QR    Enter Paste    Esc Back", cp.text);
    }

    /// The session picker. `name` is the selected session's, for `zmx attach` over SSH.
    pub fn session_modal(
        &mut self,
        picker: &Picker,
        rows: &[Row],
        name: &str,
        current: usize,
        th: Theme,
    ) {
        let cp = th.chrome();
        self.fill_rect(0, 0, LCD_W as i32, LCD_H as i32, th.bg());
        self.ui_str(6, 5, &format!("Sessions   {} of {}", picker.sel + 1, rows.len()), cp.accent);
        let nx = LCD_W as i32 - 6 - name.width().min(24) as i32 * 6;
        self.ui_str_clip(nx, 5, name, 24, cp.text);
        for (n, row) in rows.iter().enumerate().skip(picker.top()).take(PICKER_ROWS) {
            let y = 19 + (n - picker.top()) as i32 * 22;
            let selected = n == picker.sel;
            let bg = if selected { cp.pill_act } else { cp.panel };
            let fg = if selected { th.on_active() } else { cp.text };
            self.fill_rect(4, y, LCD_W as i32 - 8, 20, bg);
            if n == current {
                self.fill_rect(4, y, 2, 20, cp.accent);
            }
            self.ui_str(9, y + 6, &(n + 1).to_string(), fg);
            if selected && picker.confirm {
                self.ui_str(24, y + 6, "End it? Backspace: yes   other key: no", fg);
                continue;
            }
            self.ui_str(24, y + 6, &path_tail(&row.folder, 16), fg);
            self.ui_str_clip(126, y + 6, &row.what, 23, fg);
            let (state, col) = match row.state {
                State::Idle => (String::new(), cp.text),
                State::Running => ("running".to_string(), cp.accent),
                State::Exit(0) => ("ok".to_string(), cp.ok),
                State::Exit(code) => (format!("exit {code}"), cp.err),
            };
            let x = LCD_W as i32 - 8 - state.len() as i32 * 6;
            self.ui_str(x, y + 6, &state, if selected { fg } else { col });
        }
        self.ui_str(6, 157, "Enter: open   T: new   Backspace: end   Esc: back", cp.text);
    }

    pub fn help_modal(&mut self, prefs: &Prefs, d: &Deck, th: Theme) {
        let cp = th.chrome();
        self.fill_rect(0, 0, LCD_W as i32, LCD_H as i32, th.bg());
        self.fill_rect(0, 0, LCD_W as i32, 13, cp.bar_bg);
        self.fill_rect(0, 12, LCD_W as i32, 1, cp.border);
        self.fill_rect(3, 2, 28, 9, cp.pill_act);
        self.ui_str(5, 3, "?HLP", th.on_active());
        const TITLES: [&str; 3] =
            ["cz-term & DECK Shortcuts", "ov Section & Table Keys", "Cardputer Term Toggles"];
        self.ui_str(36, 3, TITLES[d.help_tab % HELP_TABS], cp.text);

        if d.help_tab == HELP_TOGGLES {
            const CHROME: [&str; 3] = ["Bottom HUD (14px)", "Top+Bottom Bars", "Fullscreen (0px)"];
            const FONTS: [&str; 4] =
                ["ProFont12 (53c)", "ProFont15 (45c)", "ProFont11 (53c)", "Dense 4x7 (80c)"];
            const OV: [&str; 3] = ["CLI Sections", "Table 2D Pan", "Raw Pager"];
            const THEMES: [&str; 5] =
                ["Auto (czctl)", "Kali Dark", "OG Flipper", "Flipper Mono", "Catppuccin Mocha"];
            let keys = [
                "Chrome Layout",
                "Auto-Full TUI",
                "Font Size",
                "OSC 133 Marks",
                "->OV Preset",
                "Color Theme",
            ];
            let vals = [
                CHROME[prefs.chrome as usize % 3],
                if prefs.auto_full_tui { "ON (1049h)" } else { "OFF" },
                FONTS[prefs.font as usize % 4],
                if prefs.show_marks { "ON (2px bar)" } else { "OFF" },
                OV[prefs.ov_mode as usize % 3],
                THEMES[prefs.theme_pref as usize % THEMES.len()],
            ];
            for i in 0..6 {
                let ry = 16 + i as i32 * 22;
                let sel = i == d.help_sel;
                self.fill_rect(
                    6,
                    ry,
                    LCD_W as i32 - 12,
                    20,
                    if sel { cp.pill_act } else { cp.panel },
                );
                self.draw_rect(
                    6,
                    ry,
                    LCD_W as i32 - 12,
                    20,
                    if sel { cp.accent } else { cp.border },
                );
                let kcol = if sel { th.on_active() } else { cp.text };
                let vcol = if sel { kcol } else { cp.accent };
                self.ui_str(12, ry + 6, keys[i], kcol);
                let v: String = format!("< {} >", vals[i]).chars().take(31).collect();
                let vx = LCD_W as i32 - 12 - v.len() as i32 * 6;
                self.ui_str(vx, ry + 6, &v, vcol);
            }
        } else {
            // While Chawan is in front, the soft keys drive it instead.
            let soft_keys = if d.browser {
                " ^F4..^F8 (Fn+4-8) Back/URL/Links/Search/?HLP"
            } else {
                " ^F4..^F8 (Fn+4-8) <CMD / ->OV / Font / DECK / ?HLP"
            };
            let term_keys: [&str; 12] = [
                "LIVE MODE (tap sticky Fn, then Ctrl or Alt):",
                " Fn+H / ^F1 / ^F8  Open/Close Help & Toggles",
                soft_keys,
                " ^F2/F3 Bars/Theme  ^F9/F11/F12 80x24/PF12/PF15",
                " Fn+T / G / V      New / Pick session / Recents",
                " Fn+Q / W / E      1-tap DECK / <CMD / ->OV",
                " Hold ESC / ^F10   Exit term (^F10: ov first)",
                "DECK REVIEW MODE (1-tap bezel keys 4..8):",
                " [4] / [5]         Prev / Next OSC 133 Command",
                " [6] Enter/o: ov (Shift: All)    S: Save Block",
                " [7] / w           Toggle 2D Pan/Wrap (v: Font)",
                " [8] / Esc / q     Return to Live Prompt",
            ];
            const OV_KEYS: [&str; 12] = [
                "ov SECTION & 2D TABLE NAVIGATION:",
                " Space / ]       Jump to Next Section",
                " [     / ^       Jump to Previous Section",
                " S (Shift+s)     Open Interactive Sections List",
                " z               Fold / Hide Other Sections",
                " w               Toggle Line Wrap / 2D Pan",
                " Arrows          2D Scroll (Ctrl+L/R: Half-Pan)",
                " H / c / a       Pin Header / Columns / Align",
                " p               Switch Mode (cli/man/table/git)",
                " / or ?  (n/N)   Incremental Regex Search",
                " &               Filter Matching Lines (K: Clear)",
                " q or Esc        Exit ov back to cz-term",
            ];
            let (lines, headers): (&[&str], &[usize]) =
                if d.help_tab == HELP_KEYS { (&term_keys, &[0, 7]) } else { (&OV_KEYS, &[0]) };
            for (i, line) in lines.iter().enumerate() {
                let col = if headers.contains(&i) { cp.accent } else { cp.text };
                self.ui_str_clip(6, 17 + i as i32 * 11, line, 51, col);
            }
        }
        self.softkey_bar(th, HELP_SOFTKEYS, Some(d.help_tab + 1), "");
    }

    /// The main view: the live grid or DECK, plus the bars the layout shows.
    pub fn render_ui(&mut self, t: &Term, prefs: &Prefs, d: &Deck, th: Theme, clock: (u32, u32)) {
        if d.mode == Mode::Help {
            self.help_modal(prefs, d, th);
            return;
        }
        self.fill_rect(0, 0, LCD_W as i32, LCD_H as i32, th.bg());
        let is_deck = d.mode == Mode::Deck && !t.in_alt;
        let g = if is_deck {
            calc_geom(prefs.font, true, true)
        } else {
            prefs.live_geom(t.in_alt && !d.browser)
        };
        let total = t.total_vrows();
        let (ch, xpad) = (g.ch as i32, g.xpad as i32);

        if is_deck && d.unwrap {
            let end_v = total.saturating_sub(d.scroll_off).clamp(1, total.max(1));
            let mut starts = Vec::with_capacity(g.rows);
            let mut cur = end_v as isize - 1;
            while cur >= 0 && starts.len() < g.rows {
                let mut s = cur as usize;
                while s > 0 && t.vrow(s - 1).is_some_and(|r| r.wrapped) {
                    s -= 1;
                }
                starts.push(s);
                cur = s as isize - 1;
            }
            for r in 0..g.rows {
                let py = g.y0 as i32 + r as i32 * ch;
                let Some(&start) = (starts.len() > r).then(|| &starts[starts.len() - 1 - r]) else {
                    self.draw_row(xpad, py, prefs.font, th, &[], g.cols, None, None);
                    continue;
                };
                let line = logical_line(t, start);
                let from = d.pan_x.min(line.cells.len());
                let cells = &line.cells[from..];
                self.draw_row(xpad, py, prefs.font, th, cells, g.cols, None, Some(t));
                if line.cells.len() > d.pan_x + g.cols {
                    self.fill_rect(LCD_W as i32 - 2, py + 1, 2, ch - 2, th.chrome().accent);
                }
                if prefs.show_marks {
                    self.cmd_gutter(py, ch, prefs.font, th, t, line.marks, line.cmd_id);
                }
            }
        } else {
            let off = if is_deck { d.scroll_off as isize } else { 0 };
            let start_v = total as isize - g.rows as isize - off;
            for r in 0..g.rows {
                let py = g.y0 as i32 + r as i32 * ch;
                let vrow = start_v + r as isize;
                let row = if vrow >= 0 { t.vrow(vrow as usize) } else { None };
                let live_gr = if t.in_alt { vrow } else { vrow - t.sb_count() as isize };
                let cursor = (!is_deck && t.cursor_vis && live_gr == t.cy as isize).then_some(t.cx);
                let cells = row.as_ref().map_or(&[][..], |rw| rw.cells);
                self.draw_row(xpad, py, prefs.font, th, cells, g.cols, cursor, Some(t));
                if let Some(rw) = row.filter(|_| prefs.show_marks && !t.in_alt) {
                    self.cmd_gutter(py, ch, prefs.font, th, t, rw.marks, rw.cmd_id);
                }
            }
            self.draw_images(t, &g, start_v);
        }

        if g.show_top {
            self.top_statusbar(t, prefs, d, th, g.rows, clock);
        }
        if g.show_bot {
            let hint = match d.session {
                (n, count) if count > 1 => format!("{n}/{count}"),
                _ => "^Fn".to_string(),
            };
            if is_deck {
                self.softkey_bar(
                    th,
                    ["<CMD", "CMD>", "->OV", if d.unwrap { "WRAP" } else { "2D PAN" }, "LIVE"],
                    if d.unwrap { Some(3) } else { None },
                    "",
                );
            } else if d.browser {
                self.softkey_bar(th, ["BACK", "URL", "LINKS", "SEARCH", "?HLP"], None, &hint);
            } else {
                let deck_lbl = match t.latest_finished() {
                    Some(l) if l.exit_code == 0 => "DECK:OK".to_string(),
                    Some(l) => format!("DECK:!{}", l.exit_code % 100),
                    None => "DECK".to_string(),
                };
                self.softkey_bar(
                    th,
                    ["<CMD", "->OV", prefs.font.spec().short_name, &deck_lbl, "?HLP"],
                    None,
                    &hint,
                );
            }
        }
    }

    /// Kitty images over the text area, lowest `z` first. `start_v` is the view row
    /// at the top; nothing is drawn outside the text area.
    fn draw_images(&mut self, t: &Term, g: &Geom, start_v: isize) {
        let list = t.gfx.placements(t.in_alt);
        if list.is_empty() {
            return;
        }
        let (cw, ch) = (g.cw as i64, g.ch as i64);
        let (clip_x0, clip_y0) = (g.xpad as i64, g.y0 as i64);
        let (clip_x1, clip_y1) = (clip_x0 + g.cols as i64 * cw, clip_y0 + g.rows as i64 * ch);
        let mut order: Vec<_> = list.iter().collect();
        order.sort_by_key(|p| p.z);
        for p in order {
            let Some(img) = t.gfx.images.get(&p.image) else { continue };
            let vrow = if t.in_alt { p.row } else { p.row - t.sb_base_abs as i64 };
            let x0 = clip_x0 + p.col as i64 * cw + p.off.0 as i64;
            let y0 = clip_y0 + (vrow - start_v as i64) * ch + p.off.1 as i64;
            let (dw, dh) = p.dest_px(img, (g.cw, g.ch));
            let (sx, sy, sw, sh) = p.src_rect(img);
            if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
                continue;
            }
            let (xs, xe) = (x0.max(clip_x0), (x0 + dw as i64).min(clip_x1));
            let (ys, ye) = (y0.max(clip_y0), (y0 + dh as i64).min(clip_y1));
            for y in ys..ye {
                let iy = sy as usize + ((y - y0) as u64 * sh as u64 / dh as u64) as usize;
                let row = &img.rgba[iy * img.w as usize * 4..(iy + 1) * img.w as usize * 4];
                for x in xs..xe {
                    let ix = sx as usize + ((x - x0) as u64 * sw as u64 / dw as u64) as usize;
                    let [r, gr, b, a] =
                        [row[ix * 4], row[ix * 4 + 1], row[ix * 4 + 2], row[ix * 4 + 3]];
                    if a == 0 {
                        continue;
                    }
                    let c = rgb565(r, gr, b);
                    let i = y as usize * LCD_W + x as usize;
                    let a = a as u32;
                    self.buf[i] = if a == 255 { c } else { mix565(c, self.buf[i], a + (a >> 7)) };
                }
            }
        }
    }

    /// The `ov` pager, full screen.
    pub fn render_overlay(&mut self, ov: &Term, prefs: &Prefs, th: Theme) {
        self.fill_rect(0, 0, LCD_W as i32, LCD_H as i32, th.bg());
        let g = calc_geom(prefs.font, false, false);
        for r in 0..ov.rows {
            let py = g.y0 as i32 + r as i32 * g.ch as i32;
            let cursor = (ov.cursor_vis && r == ov.cy).then_some(ov.cx);
            self.draw_row(
                g.xpad as i32,
                py,
                prefs.font,
                th,
                &ov.grid[r][..ov.cols],
                ov.cols,
                cursor,
                Some(ov),
            );
        }
    }
}

/// `s` as a label of at most `cols` columns: one line, cut between two characters. A run of
/// control characters, such as a line end, is one space.
fn ui_label(s: &str, cols: usize) -> String {
    let mut out = String::new();
    let (mut used, mut in_controls) = (0, false);
    for c in s.chars() {
        if std::mem::replace(&mut in_controls, c.is_control()) && in_controls {
            continue;
        }
        let c = if in_controls { ' ' } else { c };
        used += c.width().unwrap_or(0);
        if used > cols {
            break;
        }
        out.push(c);
    }
    out
}

/// Zero-width characters that only change how others look: joiners, variation selectors, tags.
/// Fonts give some of them a picture, which is for editors. The vowels and finals of a Hangul
/// syllable are here too, because their glyphs only fit in a font that joins them.
fn is_invisible(mark: u32) -> bool {
    matches!(
        mark,
        0xAD | 0x34F
            | 0x1160..=0x11FF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xD7B0..=0xD7FF
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xE0000..=0xE0FFF
    )
}

/// The parts `mix565` weighs two colours in.
pub const MIX_PARTS: u32 = 256; // not-a-panel-dimension

/// `a` mixed into `b`: `wa` of `MIX_PARTS` parts are `a`.
pub fn mix565(a: u16, b: u16, wa: u32) -> u16 {
    let ch = |v: u16, shift: u16, mask: u16| ((v >> shift) & mask) as u32;
    let mix = |shift: u16, mask: u16| {
        let v = (ch(a, shift, mask) * wa + ch(b, shift, mask) * (MIX_PARTS - wa)) / MIX_PARTS;
        (v as u16 & mask) << shift
    };
    mix(11, 0x1F) | mix(5, 0x3F) | mix(0, 0x1F)
}

pub fn rgb_of(p: u16) -> (u8, u8, u8) {
    (
        (((p >> 11) & 0x1F) as u32 * 255 / 31) as u8,
        (((p >> 5) & 0x3F) as u32 * 255 / 63) as u8,
        ((p & 0x1F) as u32 * 255 / 31) as u8,
    )
}

#[cfg(test)]
mod phone_tests {
    use super::*;

    #[test]
    fn phone_outputs_only_compact_codes_with_a_full_quiet_zone() {
        for invalid in ["", "漢字", "line\nbreak", &"a".repeat(79), &"A".repeat(91)] {
            assert!(phone_qr(invalid).is_err());
        }
        for value in ["https://example.org", &"a".repeat(78), &"A".repeat(90)] {
            let mut canvas = Canvas::default();
            let qr = phone_qr(value);
            canvas.qr_modal(&qr, Theme::OgFlipper);
            let code = qr.unwrap();
            assert!(code.size() <= 33);
            assert_eq!(code.error_correction_level(), qrcodegen::QrCodeEcc::Low);
            let scale = LCD_H / (code.size() as usize + 8);
            assert!(scale >= 4);
            let margin = (LCD_H - code.size() as usize * scale) / 2;
            assert!(margin >= scale * 4);
            for y in 0..LCD_H {
                for x in 0..LCD_H {
                    let pixel = canvas.buf[y * LCD_W + (LCD_W - LCD_H) / 2 + x];
                    let module = |pos: usize| (pos as i32 - margin as i32).div_euclid(scale as i32);
                    assert_eq!(
                        pixel,
                        if code.get_module(module(x), module(y)) { 0 } else { u16::MAX }
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod mark_tests {
    use super::*;

    /// The pixels of the first cells of a row that holds `s`.
    fn drawn(s: &str) -> Vec<u16> {
        let mut t = Term::new(53, 1);
        t.feed(s.as_bytes());
        let mut canvas = Canvas::default();
        let cells = &t.grid[0][..t.cols];
        canvas.draw_row(0, 0, Font::Pf12, Theme::KaliDark, cells, t.cols, None, Some(&t));
        canvas.buf
    }

    #[test]
    fn labels_keep_every_script_on_one_line() {
        for s in ["中文测试", "中文测试 Kali 123", "café", "cafe\u{301} かな 한글 naïve", ""]
        {
            assert_eq!(ui_label(s, 43), s);
        }
        assert_eq!(ui_label("one\r\ntwo\tthree\x1b\x07\u{9b}四", 43), "one two three 四");
        assert_eq!(ui_label("\n中\n", 43), " 中 ");
    }

    /// The width counts columns, and the cut is never inside a character.
    #[test]
    fn labels_are_cut_between_characters() {
        for (cols, want) in [
            (0, ""),
            (1, ""),
            (2, "中"),
            (3, "中"),
            (4, "中文"),
            (5, "中文x"),
            (6, "中文x"),
            (7, "中文x测"),
        ] {
            assert_eq!(ui_label("中文x测试", cols), want, "{cols}");
        }
        // A mark stays with the last character that fits.
        assert_eq!(ui_label("cafe\u{301}s", 4), "cafe\u{301}");
        for s in ["中文测试 Kali 123 中文", "cafe\u{301} été 中", "a\r\n中\tb"] {
            for cols in 0..30 {
                let cut = ui_label(s, cols);
                assert!(cut.width() <= cols && (cut.width() + 2 > cols || cut == ui_label(s, 99)));
            }
        }
    }

    fn ui(x: i32, s: &str, cols: usize) -> Vec<u16> {
        let mut canvas = Canvas::default();
        canvas.ui_str_clip(x, 40, s, cols, u16::MAX);
        canvas.buf
    }

    /// Each character takes its own columns, with or without a font that has it.
    #[test]
    fn labels_draw_wide_characters_in_two_columns() {
        for (s, x) in [("中A", 12), ("é中A", 18), ("e\u{301}A", 6), ("中文测试A", 48)] {
            let both = ui(4, s, 43);
            let alone = ui(4 + x, "A", 1);
            for (i, &p) in both.iter().enumerate().filter(|(i, _)| (i % LCD_W) as i32 >= 4 + x) {
                assert_eq!(p, alone[i], "{s:?}");
            }
        }
        assert!(ui(4, "中", 43) != ui(4, "??", 43) && ui(4, "中", 43) != ui(4, "", 43));
    }

    #[test]
    fn labels_end_at_their_right_border() {
        for s in ["中".repeat(60), format!("x{}", "中".repeat(60)), "x".repeat(99)] {
            for (x, cols) in [(52, 43), (52, 42), (52, 64), (126, 23)] {
                let end = (x + cols as i32 * 6).min(LCD_W as i32);
                let buf = ui(x, &s, cols);
                let lit = (0..buf.len()).filter(|&i| buf[i] != 0).map(|i| (i % LCD_W) as i32);
                let last = lit.max().unwrap();
                assert!((end - 13..end).contains(&last), "{x} {cols}: {last}");
            }
        }
        // At the edge of the screen too, a character is whole or not there.
        for x in LCD_W as i32 - 30..LCD_W as i32 - 12 {
            let whole = (LCD_W as i32 - x) / 12;
            assert!(ui(x, "中中中", 9) == ui(x, &"中".repeat(whole as usize), 9), "{x}");
        }
        let edge = LCD_W as i32 - 5;
        assert!(ui(edge, "x", 9).iter().any(|&p| p != 0));
        assert!(ui(edge + 1, "x", 9).iter().all(|&p| p == 0));
    }

    #[test]
    fn marks_without_a_picture_change_nothing() {
        for (plain, marked) in [("❤x", "❤\u{fe0f}x"), ("ex", "e\u{200d}\u{e0067}x")] {
            assert!(drawn(plain) == drawn(marked), "{marked:?}");
        }
    }

    #[test]
    fn a_mark_is_drawn_over_its_character_only() {
        if crate::glyphs::Fallback::default().get(0x301, 6, 12, 1).is_none() {
            return;
        }
        let (plain, marked) = (drawn("aeb"), drawn("ae\u{301}b"));
        let changed: Vec<usize> = (0..plain.len()).filter(|&i| plain[i] != marked[i]).collect();
        assert!(!changed.is_empty());
        assert!(changed.iter().all(|i| (6..12).contains(&(i % LCD_W)) && i / LCD_W < 12));
    }
}
