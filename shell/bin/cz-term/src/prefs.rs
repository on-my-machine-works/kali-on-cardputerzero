//! Saved settings (`czctl/term.conf`), the screen geometry for each font and chrome
//! layout, and the shell theme lookup.

use std::path::PathBuf;

use crate::term::MAX_ROWS;
use crate::theme::{Theme, TPREF_COUNT};

pub const LCD_W: usize = 320; // not-a-panel-dimension
pub const LCD_H: usize = 170; // not-a-panel-dimension
pub const TOP_BAR_H: usize = 12;
pub const BOT_BAR_H: usize = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Font {
    Pf12 = 0,
    Pf15 = 1,
    Pf11 = 2,
    Dense = 3,
}

pub const FONT_COUNT: u8 = 4;

pub struct FontSpec {
    pub cols: usize,
    pub cw: usize,
    pub ch: usize,
    pub xpad: usize,
    pub short_name: &'static str,
}

impl Font {
    pub fn from_index(i: u8) -> Font {
        match i % FONT_COUNT {
            1 => Font::Pf15,
            2 => Font::Pf11,
            3 => Font::Dense,
            _ => Font::Pf12,
        }
    }

    pub fn next(self) -> Font {
        Font::from_index(self as u8 + 1)
    }

    pub fn spec(self) -> FontSpec {
        match self {
            Font::Pf12 => FontSpec { cols: 53, cw: 6, ch: 12, xpad: 2, short_name: "PF12" },
            Font::Pf15 => FontSpec { cols: 45, cw: 7, ch: 15, xpad: 3, short_name: "PF15" },
            Font::Pf11 => FontSpec { cols: 53, cw: 6, ch: 11, xpad: 2, short_name: "PF11" },
            Font::Dense => FontSpec { cols: 80, cw: 4, ch: 7, xpad: 0, short_name: "80c" },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromeMode {
    /// The 14 px soft key bar at the bottom.
    Hud = 0,
    /// A 12 px status bar at the top and the soft key bar.
    Bars = 1,
    /// No chrome: the grid uses the whole LCD.
    Full = 2,
}

pub const CHROME_COUNT: u8 = 3;

impl ChromeMode {
    pub fn from_index(i: u8) -> ChromeMode {
        match i % CHROME_COUNT {
            1 => ChromeMode::Bars,
            2 => ChromeMode::Full,
            _ => ChromeMode::Hud,
        }
    }
}

pub const OV_PRESET_COUNT: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub chrome: ChromeMode,
    /// Alternate-screen apps (htop, vim) get the whole LCD.
    pub auto_full_tui: bool,
    pub font: Font,
    pub show_marks: bool,
    /// 0 `--cli`, 1 `--table`, 2 `--raw` for `cz-ov`.
    pub ov_mode: u8,
    /// 0 Auto, 1 Kali Dark, 2 OG Flipper, 3 Flipper Mono, 4 Catppuccin Mocha.
    pub theme_pref: u8,
}

/// The rows and columns of the grid and where it sits on the LCD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geom {
    pub cols: usize,
    pub rows: usize,
    pub cw: usize,
    pub ch: usize,
    pub xpad: usize,
    pub y0: usize,
    pub show_top: bool,
    pub show_bot: bool,
}

pub fn calc_geom(font: Font, show_top: bool, show_bot: bool) -> Geom {
    let s = font.spec();
    let top_px = if show_top { TOP_BAR_H } else { 0 };
    let bot_px = if show_bot { BOT_BAR_H } else { 0 };
    let avail_h = LCD_H - top_px - bot_px;
    let rows = (avail_h / s.ch).clamp(1, MAX_ROWS);
    Geom {
        cols: s.cols,
        rows,
        cw: s.cw,
        ch: s.ch,
        xpad: s.xpad,
        y0: top_px + (avail_h - rows * s.ch) / 2,
        show_top,
        show_bot,
    }
}

impl Prefs {
    pub fn defaults(font: Font, explicit_cmd: bool) -> Prefs {
        Prefs {
            chrome: if explicit_cmd { ChromeMode::Full } else { ChromeMode::Hud },
            auto_full_tui: true,
            font,
            show_marks: true,
            ov_mode: 0,
            theme_pref: 0,
        }
    }

    /// Reads `term.conf` over the defaults. With a command to run, the saved chrome is
    /// ignored: apps open full screen.
    pub fn load(font: Font, explicit_cmd: bool) -> Prefs {
        let mut p = Prefs::defaults(font, explicit_cmd);
        if let Some(text) = conf_path().and_then(|path| std::fs::read_to_string(path).ok()) {
            p.apply(&text, explicit_cmd);
        }
        p
    }

    fn apply(&mut self, text: &str, explicit_cmd: bool) {
        for line in text.lines() {
            let Some((key, val)) = line.split_once('=') else { continue };
            let val = val.split(|c: char| c.is_ascii_whitespace()).next().unwrap_or("");
            let v = atoi(val);
            match key {
                "chrome" if !explicit_cmd && (0..CHROME_COUNT as i64).contains(&v) => {
                    self.chrome = ChromeMode::from_index(v as u8)
                }
                "auto_full_tui" => self.auto_full_tui = v != 0,
                "font" if (0..FONT_COUNT as i64).contains(&v) => {
                    self.font = Font::from_index(v as u8)
                }
                "show_marks" => self.show_marks = v != 0,
                "ov_mode" if (0..OV_PRESET_COUNT as i64).contains(&v) => self.ov_mode = v as u8,
                "theme_pref" if (0..TPREF_COUNT as i64).contains(&v) => self.theme_pref = v as u8,
                _ => {}
            }
        }
    }

    pub fn to_conf(&self) -> String {
        format!(
            "chrome={}\nauto_full_tui={}\nfont={}\nshow_marks={}\nov_mode={}\ntheme_pref={}\n",
            self.chrome as u8,
            self.auto_full_tui as u8,
            self.font as u8,
            self.show_marks as u8,
            self.ov_mode,
            self.theme_pref
        )
    }

    pub fn save(&self) {
        let Some(path) = conf_path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, self.to_conf());
    }

    /// The grid in LIVE mode: alternate-screen apps get the whole LCD when
    /// `auto_full_tui` is on.
    pub fn live_geom(&self, in_alt: bool) -> Geom {
        if in_alt && self.auto_full_tui {
            return calc_geom(self.font, false, false);
        }
        let top = self.chrome == ChromeMode::Bars;
        let bot = matches!(self.chrome, ChromeMode::Hud | ChromeMode::Bars);
        calc_geom(self.font, top, bot)
    }
}

/// `atoi` on a settings value: a leading number, 0 when there is none.
fn atoi(s: &str) -> i64 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let n: i64 = digits
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0i64, |a, d| (a * 10 + (d - b'0') as i64).min(i32::MAX as i64));
    if neg {
        -n
    } else {
        n
    }
}

pub fn user_home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(h));
    }
    home_of_uid(unsafe { libc::geteuid() })
}

fn home_of_uid(uid: libc::uid_t) -> Option<PathBuf> {
    // SAFETY: getpwuid returns a pointer into static storage or null; it is read at
    // once and not kept. Only the main thread calls this.
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() || (*pw).pw_dir.is_null() {
            return None;
        }
        let dir = std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned();
        (!dir.is_empty()).then(|| PathBuf::from(dir))
    }
}

fn conf_path() -> Option<PathBuf> {
    czctl_file("term.conf")
}

/// The path of one of czctl's settings files.
pub fn czctl_file(name: &str) -> Option<PathBuf> {
    let config = match std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => user_home()?.join(".config"),
    };
    Some(config.join("czctl").join(name))
}

/// The shell's theme: `FLIPCTL_THEME`, or the first line of the czctl or flipctl theme
/// file under XDG_CONFIG_HOME, HOME, or the home of the user who ran sudo.
pub fn system_theme() -> Theme {
    if let Ok(env) = std::env::var("FLIPCTL_THEME") {
        if !env.is_empty() {
            return Theme::from_name(&env);
        }
    }
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()) {
        let x = PathBuf::from(x);
        paths.push(x.join("czctl/theme"));
        paths.push(x.join("flipctl/theme"));
    }
    if let Some(h) = user_home() {
        paths.push(h.join(".config/czctl/theme"));
        paths.push(h.join(".config/flipctl/theme"));
    }
    if let Some(uid) = std::env::var("SUDO_UID").ok().and_then(|u| u.parse::<libc::uid_t>().ok()) {
        if let Some(h) = home_of_uid(uid) {
            paths.push(h.join(".config/czctl/theme"));
        }
    }
    for p in paths {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Some(first) = text.lines().next() {
                return Theme::from_name(first);
            }
        }
    }
    Theme::KaliDark
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_matches_the_four_fonts() {
        let g = calc_geom(Font::Pf12, false, true);
        assert_eq!((g.cols, g.rows, g.y0), (53, 13, 0));
        assert_eq!(calc_geom(Font::Pf12, false, false).rows, 14);
        assert_eq!(calc_geom(Font::Pf15, false, true).rows, 10);
        assert_eq!(calc_geom(Font::Pf11, false, false).rows, 15);
        let d = calc_geom(Font::Dense, true, true);
        // 20 rows of 7 px fill 140 of the 170 - 12 - 14 px between the bars.
        assert_eq!((d.cols, d.rows, d.y0), (80, 20, 12 + (LCD_H - 12 - 14 - 140) / 2));
        assert_eq!(calc_geom(Font::Dense, false, false).rows, 24);
    }

    #[test]
    fn settings_round_trip_and_ignore_bad_values() {
        let mut p = Prefs::defaults(Font::Pf12, false);
        p.apply("chrome=1\nfont=3\ntheme_pref=9\nov_mode=2 \nshow_marks=0\njunk\n", false);
        assert_eq!(
            (p.chrome, p.font, p.theme_pref, p.ov_mode, p.show_marks),
            (ChromeMode::Bars, Font::Dense, 0, 2, false)
        );
        let mut q = Prefs::defaults(Font::Pf12, false);
        q.apply(&p.to_conf(), false);
        assert_eq!(p, q);
        let mut cmd = Prefs::defaults(Font::Pf12, true);
        cmd.apply("chrome=0\n", true);
        assert_eq!(cmd.chrome, ChromeMode::Full);
    }
}
