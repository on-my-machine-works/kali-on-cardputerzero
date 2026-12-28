//! The fixed 320x170 pixel budget and exact pixel-font measurement, from the
//! shell's own metrics (`crates/flipper-ui/tokens.toml` and `flipctl_app::font`).
//! Nothing in cz-deck reflows: every screen is laid out against these constants.

/// Panel width (ST7789v3 landscape).
pub const WIDTH: u32 = flipctl_app::theme::PANEL_W as u32;
/// Panel height.
pub const HEIGHT: u32 = flipctl_app::theme::PANEL_H as u32;
/// The shell's status bar (`status_bar_h`).
pub const STATUS_H: u32 = 13;
/// The breadcrumb line (`crumb-y`).
pub const CRUMB_Y: u32 = 15;
/// Top of the body viewport: the breadcrumb's band ends here.
pub const BODY_Y: u32 = 28;
/// Body viewport height, down to just above the soft tabs (28..156).
pub const BODY_H: u32 = 128;
/// Top of the soft tabs (`button_h` = 14 above the panel's bottom edge).
pub const SOFT_Y: u32 = 156;
/// Soft tab height (`button_h`).
pub const SOFT_H: u32 = 14;
/// Soft tab width and the step between slot left edges (`button_w`, `button_w + button_gap`).
pub const SOFT_W: u32 = 52;
pub const SOFT_STEP: u32 = 56;
/// Left edge of slot 0 (`soft_bar_x`): the slots centre on x = 48, 104, 160, 216, 272.
pub const SOFT_X: u32 = 22;
/// Column header / input bar inside the body (rule at y12, rows from y14).
pub const HEADER_H: u32 = 14;
/// Two-line rich table row height (4 rows @ 28px = 112px; 14 + 112 = 126 <= 128).
pub const ROW_H: u32 = 28;
/// Rows visible in a two-line rich `DeckTable` body.
pub const TABLE_ROWS: usize = 4;
/// Single-line compact table row height (5 rows @ 22px = 110px; 14 + 110 = 124 <= 128).
pub const COMPACT_ROW_H: u32 = 22;
/// Rows visible in a single-line compact `DeckTable` body.
pub const COMPACT_ROWS: usize = 5;
/// Key/value line height in a `DeckDetail` body (the shell's `item_h`).
pub const LINE_H: u32 = 12;
/// Lines visible in a `DeckDetail` body (15 + 9 * 12 = 123 <= 128).
pub const DETAIL_LINES: usize = 9;
/// Nominal character cell width used by character-count helpers.
pub const CELL_W: u32 = 6;
/// Characters that fit across the full panel width at nominal cell width.
pub const COLS: usize = (WIDTH / CELL_W) as usize;

/// Characters that fit in `px` pixels at nominal 6px advance.
pub const fn cols(px: u32) -> usize {
    (px / CELL_W) as usize
}

fn char_advance(font: &flipctl_app::font::BitmapFont, c: char, fallback_non_ascii: u32) -> u32 {
    if (' '..='~').contains(&c) {
        u32::from(font.glyph(c).advance)
    } else {
        fallback_non_ascii
    }
}

/// Exact pixel width of `text` in the row font (`Busy9px` at 16px), with a
/// conservative bound for embedded non-ASCII symbols (`→`, `…`, `Δ`).
pub fn row_px(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let sum: u32 = text
        .chars()
        .map(|c| {
            let clean = if c.is_control() { ' ' } else { c };
            char_advance(&flipctl_app::font::ROW, clean, 8)
        })
        .sum();
    sum.saturating_sub(1)
}

/// Exact pixel width of `text` in the title font (`HaxrCorp 4090` at 16px).
pub fn title_px(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let sum: u32 = text
        .chars()
        .map(|c| {
            let clean = if c.is_control() { ' ' } else { c };
            char_advance(&flipctl_app::font::TITLE, clean, 8)
        })
        .sum();
    sum.saturating_sub(1)
}

/// Fit `text` to `max_px` pixels in the row font (`Busy9px`), appending `…`
/// only when `text` actually exceeds `max_px`. Never truncates short strings
/// like `"HTTP"` (19px) or `"10.0.20.15"` (47px) prematurely.
pub fn fit_px(text: &str, max_px: u32) -> String {
    fit_with(text, max_px, row_px)
}

/// Fit `text` to `max_px` pixels in the title font (`HaxrCorp 4090`).
pub fn fit_title_px(text: &str, max_px: u32) -> String {
    fit_with(text, max_px, title_px)
}

fn fit_with(text: &str, max_px: u32, measure: fn(&str) -> u32) -> String {
    if max_px == 0 {
        return String::new();
    }
    let clean: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if measure(&clean) <= max_px {
        return clean;
    }
    let ell = '…';
    let ell_w = measure("…");
    if max_px <= ell_w {
        return String::new();
    }
    let mut out = String::new();
    for ch in clean.chars() {
        let mut probe = out.clone();
        probe.push(ch);
        probe.push(ell);
        if measure(&probe) > max_px {
            break;
        }
        out.push(ch);
    }
    out.push(ell);
    out
}

/// Breaks `text` into lines of at most `max_px` pixels in the row font: at its own line ends, at
/// spaces, and inside a word that is longer than a line.
pub fn wrap_px(text: &str, max_px: u32) -> Vec<String> {
    let mut lines = Vec::new();
    for part in text.lines() {
        let clean: String = part.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let mut line = String::new();
        for word in clean.split_inclusive(' ') {
            if !line.is_empty() && row_px(&format!("{line}{}", word.trim_end())) > max_px {
                lines.push(std::mem::take(&mut line));
            }
            for c in word.chars() {
                if !line.is_empty() && c != ' ' && row_px(&format!("{line}{c}")) > max_px {
                    lines.push(std::mem::take(&mut line));
                }
                line.push(c);
            }
        }
        lines.push(line);
    }
    for line in &mut lines {
        line.truncate(line.trim_end().len());
    }
    lines
}

/// Truncate `text` to at most `max` characters, ending in `…` when cut.
/// Control characters become spaces.
pub fn fit(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let clean = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let count = text.chars().count();
    if count <= max {
        return clean.collect();
    }
    let mut out: String = clean.take(max - 1).collect();
    out.push('…');
    out
}

/// Pad or truncate to exactly `width` characters (left aligned).
pub fn pad(text: &str, width: usize) -> String {
    let mut s = fit(text, width);
    let n = s.chars().count();
    s.extend(std::iter::repeat_n(' ', width.saturating_sub(n)));
    s
}

/// `true` when `text` fits in `px` pixels of nominal monospace cells.
pub fn fits(text: &str, px: u32) -> bool {
    text.chars().count() <= cols(px)
}

/// Human byte count in at most 6 chars: `999B`, `12.3K`, `4.1M`, `2.0G`.
pub fn human_bytes(n: u64) -> String {
    const K: f64 = 1024.0;
    let f = n as f64;
    if f < K {
        format!("{n}B")
    } else if f < K * K {
        format!("{:.1}K", f / K)
    } else if f < K * K * K {
        format!("{:.1}M", f / K / K)
    } else {
        format!("{:.1}G", f / K / K / K)
    }
}

/// Human rate (bytes/s) as `KB/s` text, at most 8 chars: `0.4KB/s`, `125KB/s`, `3.2MB/s`.
pub fn human_rate(bytes_per_s: f64) -> String {
    let kb = bytes_per_s / 1024.0;
    if kb < 10.0 {
        format!("{kb:.1}KB/s")
    } else if kb < 1000.0 {
        format!("{kb:.0}KB/s")
    } else {
        format!("{:.1}MB/s", kb / 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_budget_is_exact() {
        const {
            assert!(STATUS_H < CRUMB_Y && CRUMB_Y + LINE_H < BODY_Y);
        }
        assert_eq!(BODY_Y + BODY_H, SOFT_Y);
        assert_eq!(SOFT_Y + SOFT_H, HEIGHT);
        assert!(HEADER_H + ROW_H * TABLE_ROWS as u32 <= BODY_H);
        assert!(HEADER_H + COMPACT_ROW_H * COMPACT_ROWS as u32 <= BODY_H);
        assert!(15 + LINE_H * DETAIL_LINES as u32 <= BODY_H);
        for (i, centre) in [48, 104, 160, 216, 272].into_iter().enumerate() {
            assert_eq!(SOFT_X + i as u32 * SOFT_STEP + SOFT_W / 2, centre, "slot {i} over key {}", i + 4);
        }
        assert_eq!(COLS, 53);
    }

    #[test]
    fn fit_and_fit_px() {
        assert_eq!(fit("api.example.com", 20), "api.example.com");
        assert_eq!(fit("api.example.com", 8), "api.exa…");
        assert_eq!(fit("abc", 0), "");
        assert_eq!(fit("a\tb", 5), "a b");
        assert_eq!(fit("ΔPORT", 5).chars().count(), 5);
        assert!(fits(&fit("x".repeat(100).as_str(), cols(64)), 64));

        // Pixel measurement keeps short proportional words intact ("HTTP" fits in 30px!).
        assert_eq!(fit_px("HTTP", 30), "HTTP");
        assert_eq!(fit_px("LLMNR", 38), "LLMNR");
        let cut = fit_px("unn-89-187-183-125.cdn77.com", 96);
        assert!(cut.ends_with('…') && row_px(&cut) <= 96, "{cut} -> {}px", row_px(&cut));
    }

    #[test]
    fn wrap_px_keeps_every_character_and_the_width() {
        let text = "Meet at the north gate, then go on to relay 7";
        let lines = wrap_px(text, 96);
        assert!(lines.len() > 2 && lines.iter().all(|l| row_px(l) <= 96), "{lines:?}");
        assert_eq!(lines.join(" "), text, "it breaks at the spaces");

        let word = "0123456789abcdef".repeat(6);
        let lines = wrap_px(&word, 96);
        assert!(lines.len() > 2 && lines.iter().all(|l| row_px(l) <= 96), "{lines:?}");
        assert_eq!(lines.concat(), word);

        assert_eq!(wrap_px("one\ntwo\tthree", 200), ["one", "two three"]);
        assert!(wrap_px("", 96).is_empty());
    }

    #[test]
    fn pad_is_exact_width() {
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(pad("abcdef", 4), "abc…");
    }

    #[test]
    fn human_units() {
        assert_eq!(human_bytes(512), "512B");
        assert_eq!(human_bytes(2048), "2.0K");
        assert_eq!(human_rate(512.0), "0.5KB/s");
        assert_eq!(human_rate(200.0 * 1024.0), "200KB/s");
        assert_eq!(human_rate(3.0 * 1024.0 * 1024.0), "3.0MB/s");
    }
}
