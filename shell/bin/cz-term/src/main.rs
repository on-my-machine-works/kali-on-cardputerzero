//! cz-term: a ProFont framebuffer terminal for the CardputerZero's 320x170 LCD, with
//! OSC 133 command marks, DECK scrollback review, Quick Help, and an embedded `ov`
//! pager. It draws straight to `/dev/fb_lcd` and reads the keyboards from evdev.
//!
//! Live shortcuts (`Fn` is sticky; pair it with Ctrl or Opt, and `1..0/O/P` are F1..F12):
//! Fn+H help; Fn+Q/W/E DECK, previous command, ov; Ctrl/Opt+F4 DECK at the previous
//! command, F5 ov, F6 font, F7 DECK, F1/F8 help, F2 bars, F3 theme, F9/F11/F12 fonts,
//! F10 (or hold Esc 1.2 s) close ov or exit.

mod deck;
mod fonts;
mod gfx;
mod glyphs;
mod input;
mod prefs;
mod render;
mod sixel;
mod sys;
mod term;
mod theme;
mod uifont;

use std::ffi::{CString, OsString};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};

use deck::{export_cmd_or_all, Deck, Mode};
use input::{key, InputDev, KeyEvent, Mods, Xkb, SYM_MAX};
use prefs::{calc_geom, ChromeMode, Font, Prefs, CHROME_COUNT, OV_PRESET_COUNT};
use render::Canvas;
use sys::{Framebuffer, Pty, Spawn};
use term::{Term, MAX_ROWS, SB_CAP};
use theme::{Theme, TPREF_COUNT};

static RUNNING: AtomicBool = AtomicBool::new(true);
static CHILD_EXITED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: libc::c_int) {
    RUNNING.store(false, Ordering::SeqCst);
}

extern "C" fn on_child(_: libc::c_int) {
    CHILD_EXITED.store(true, Ordering::SeqCst);
}

/// czctl's app switcher hides the terminal with `SIGUSR1` and brings it back with
/// `SIGUSR2`. Hidden, it keeps reading the programs' output, so they run on, but it
/// neither draws nor takes keys: the screen and the keypad are czctl's.
static HIDE: AtomicBool = AtomicBool::new(false);
static SHOW: AtomicBool = AtomicBool::new(false);

extern "C" fn on_hide(_: libc::c_int) {
    HIDE.store(true, Ordering::SeqCst);
}

extern "C" fn on_show(_: libc::c_int) {
    SHOW.store(true, Ordering::SeqCst);
}

/// The version number in XTVERSION replies.
pub const VERSION_NUM: &str = "3.1";
const VERSION: &str = "cz-term 3.1 (CardputerZero OSC 133 + DECK + ov, Rust)";
const USAGE: &str = "Usage: cz-term [--std|--large|--11|--80] [--hud|--bars|--full] [--keep-cwd] [-- CMD ARGS...]\n\
CardputerZero shortcuts: Fn+H (?HLP), Ctrl/Opt+F4..F8 (<CMD/->OV/Font/DECK/?HLP), Ctrl/Opt+F2 (Bars), Ctrl/Opt+F10 or Hold ESC (Exit)";

struct Args {
    font: Font,
    font_set: bool,
    chrome: Option<ChromeMode>,
    keep_cwd: bool,
    cmd: Vec<OsString>,
}

/// Flags come first; the first word that is not a known flag starts the command.
fn parse_args(argv: Vec<OsString>) -> Result<Args, i32> {
    let mut a =
        Args { font: Font::Pf12, font_set: false, chrome: None, keep_cwd: false, cmd: Vec::new() };
    let mut i = 0;
    while i < argv.len() && argv[i].as_bytes().first() == Some(&b'-') {
        match argv[i].to_str().unwrap_or("") {
            "--std" => (a.font, a.font_set) = (Font::Pf12, true),
            "--large" => (a.font, a.font_set) = (Font::Pf15, true),
            "--11" => (a.font, a.font_set) = (Font::Pf11, true),
            "--80" => (a.font, a.font_set) = (Font::Dense, true),
            "--hud" => a.chrome = Some(ChromeMode::Hud),
            "--bars" => a.chrome = Some(ChromeMode::Bars),
            "--full" => a.chrome = Some(ChromeMode::Full),
            "--keep-cwd" => a.keep_cwd = true,
            "-v" | "--version" => {
                println!("{VERSION}");
                return Err(0);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Err(0);
            }
            "--" => {
                i += 1;
                break;
            }
            _ => break,
        }
        i += 1;
    }
    a.cmd = argv[i..].to_vec();
    Ok(a)
}

fn cstr(s: impl AsRef<[u8]>) -> CString {
    CString::new(s.as_ref().iter().copied().filter(|&b| b != 0).collect::<Vec<u8>>())
        .unwrap_or_default()
}

/// The environment every child gets.
fn child_env() -> Vec<(CString, CString)> {
    vec![(cstr("TERM"), cstr("xterm-256color")), (cstr("COLORTERM"), cstr("truecolor"))]
}

/// What every child must not inherit. The PTY carries the size: with `LINES` and
/// `COLUMNS` set, ncurses would keep that size through every resize (a TUI would
/// not grow when Auto-Full TUI hides the bars), and a shell exports them on.
fn child_unset() -> Vec<CString> {
    ["LD_PRELOAD", "LINES", "COLUMNS"].iter().map(cstr).collect()
}

const DEMO: &str =
    "\x1b]133;A\x07\x1b[1;32mkali@cz\x1b[0m:\x1b[1;34m~\x1b[0m$ \x1b]133;B\x07ip -br -4 a\r\n\
\x1b]133;C\x07wlan0  UP  192.168.1.42/24\r\n\
usb0   UP  10.55.0.1/24  (OTG Net+HID)\r\n\
\x1b]133;D;0\x07\
\x1b]133;A\x07\x1b[1;32mkali@cz\x1b[0m:\x1b[1;34m~\x1b[0m$ \x1b]133;B\x07nmap -F 10.55.0.2\r\n\
\x1b]133;C\x07PORT   STATE SERVICE\r\n\
22/tcp open  ssh\r\n\
\x1b]133;D;0\x07\
\x1b]133;A\x07\x1b[1;32mkali@cz\x1b[0m:\x1b[1;34m~\x1b[0m$ \x1b]133;B\x07";

/// `CZ_DUMP_PPM=path [CZ_DUMP_MODE=live|deck|help|help1|help2] [CZ_DUMP_INPUT=file]`:
/// render a demo frame (or the screen after `file`) to a PPM file instead of running,
/// for tests.
fn dump_demo(path: &str, prefs: &Prefs, th: Theme) -> i32 {
    let g = prefs.live_geom(false);
    let mut t = Term::new(g.cols, g.rows);
    t.cell = (g.cw, g.ch);
    *t.colors = th.colors();
    // CZ_DUMP_INPUT=file feeds that file instead of the demo text.
    match std::env::var_os("CZ_DUMP_INPUT") {
        Some(p) => t.feed(&std::fs::read(p).unwrap_or_default()),
        None => t.feed(DEMO.as_bytes()),
    }
    let (battery, charging) = sys::battery();
    let mut d = Deck { battery, charging, ..Deck::default() };
    match std::env::var("CZ_DUMP_MODE").as_deref() {
        Ok("deck") => {
            d.mode = Mode::Deck;
            d.jump_cmd(&t, prefs, -1);
        }
        Ok("help") => d.mode = Mode::Help,
        Ok("help1") => (d.mode, d.help_tab) = (Mode::Help, 1),
        Ok("help2") => (d.mode, d.help_tab) = (Mode::Help, 2),
        _ => {}
    }
    let mut c = Canvas::default();
    c.render_ui(&t, prefs, &d, th, sys::local_hm());
    if std::fs::write(path, c.to_ppm()).is_ok() {
        0
    } else {
        1
    }
}

struct Overlay {
    pty: Pty,
    term: Term,
}

struct App {
    recent: Option<cz_hub::recent::Recent>,
    term: Term,
    prefs: Prefs,
    deck: Deck,
    sys_theme: Theme,
    /// The theme `term.colors` was last filled from.
    colors_of: Option<Theme>,
    /// The size the PTY was last given: columns, rows and cell pixels.
    pty_dims: (usize, usize, (usize, usize)),
    /// When the foreground program was last looked at.
    fg_checked: f64,
    pty: Pty,
    ov: Option<Overlay>,
    inputs: Vec<InputDev>,
    sym: [u8; SYM_MAX],
    xkb: Option<Xkb>,
    mods: Mods,
    esc_down_at: Option<f64>,
    /// Swallow repeats after waking the display or accepting a paste.
    wake_swallow: Option<u16>,
    /// Behind czctl's switcher (`SIGUSR1`): nothing is drawn and keys are dropped.
    hidden: bool,
    dirty: bool,
}

impl App {
    fn theme(&self) -> Theme {
        theme::from_pref(self.prefs.theme_pref, self.sys_theme)
    }

    /// Keeps the colours programs can query in step with the theme.
    fn sync_colors(&mut self) {
        let th = self.theme();
        if self.colors_of != Some(th) {
            self.colors_of = Some(th);
            *self.term.colors = th.colors();
        }
    }

    fn flush_replies(&mut self) {
        if !self.term.replies.is_empty() {
            self.pty.write(&self.term.replies);
            self.term.replies.clear();
        }
    }

    /// Notices Chawan coming to the front or leaving it. Output is checked at
    /// most every 250 ms, and always before a screen switch, so the size is
    /// right from the program's first query.
    fn sync_browser(&mut self, out: &[u8]) {
        let switch = out.windows(7).any(|w| w == b"\x1b[?1049" || w == b"\x1b[?1047");
        self.check_browser(switch);
    }

    /// Looks at the foreground program, at most every 250 ms unless `force`.
    /// Chawan leaves the alternate screen before it exits, so while the browser
    /// keys show, the main loop keeps asking until the shell is back.
    fn check_browser(&mut self, force: bool) {
        let now = sys::monotonic();
        if !force && now - self.fg_checked < 0.25 {
            return;
        }
        self.fg_checked = now;
        let browser = self.pty.foreground().as_deref() == Some("cha");
        if browser != self.deck.browser {
            self.deck.browser = browser;
            self.sync_live_geom();
            self.dirty = true;
        }
    }

    /// Feeds the main PTY; returns false when it is closed.
    fn drain_main(&mut self) -> Option<bool> {
        let mut buf = Vec::new();
        let r = self.pty.read_all(&mut buf);
        if !buf.is_empty() {
            self.sync_browser(&buf);
            self.sync_colors();
            self.term.feed(&buf);
            self.flush_replies();
        }
        r.map(|n| n > 0)
    }

    /// Resizes the grid to the layout, and tells the PTY when its size changed. A
    /// new font with the same grid size still changes the pixel size, which
    /// programs that draw images need to hear about.
    fn sync_live_geom(&mut self) {
        // Chawan keeps the user's bars, so its soft keys show.
        let alt_full = !self.deck.browser;
        let (main_g, alt_g) = (self.prefs.live_geom(false), self.prefs.live_geom(alt_full));
        self.term.screen_sizes = Some([(main_g.cols, main_g.rows), (alt_g.cols, alt_g.rows)]);
        let g = if self.term.in_alt { alt_g } else { main_g };
        self.term.cell = (g.cw, g.ch);
        self.term.resize(g.cols, g.rows);
        let dims = (self.term.cols, self.term.rows, self.term.cell);
        if dims != self.pty_dims {
            self.pty_dims = dims;
            self.pty.resize(dims.0, dims.1, dims.2);
        }
    }

    fn resize_overlay(&mut self) {
        let g = calc_geom(self.prefs.font, false, false);
        if let Some(ov) = &mut self.ov {
            let cell_changed = ov.term.cell != (g.cw, g.ch);
            ov.term.cell = (g.cw, g.ch);
            if ov.term.resize(g.cols, g.rows) || cell_changed {
                ov.pty.resize(ov.term.cols, ov.term.rows, ov.term.cell);
            }
        }
    }

    /// Back from czctl's switcher: what was typed there was czctl's, the modifiers
    /// may have changed, and the screen holds czctl's last frame.
    fn show_again(&mut self) {
        self.hidden = false;
        for d in &mut self.inputs {
            d.read_keys();
        }
        (self.mods.shift, self.mods.ctrl, self.mods.alt) = input::sync_modifiers(&self.inputs);
        self.esc_down_at = None;
        self.wake_swallow = None;
        self.dirty = true;
    }

    fn close_overlay(&mut self) {
        self.ov = None;
        (self.mods.shift, self.mods.ctrl, self.mods.alt) = input::sync_modifiers(&self.inputs);
        self.dirty = true;
    }

    /// Opens command output (or all scrollback) in the `ov` pager. False when there
    /// was nothing to export.
    fn open_overlay(&mut self, all: bool) -> bool {
        let Some((buf, caption)) = export_cmd_or_all(&self.term, &self.deck, all) else {
            return false;
        };
        let Some(fd) = sys::anon_buffer(&buf) else { return false };
        let env_ov = std::env::var("CZ_OV_BIN").ok().filter(|s| !s.is_empty());
        let mut prog = env_ov.clone().unwrap_or_else(|| "/usr/bin/cz-ov".into());
        let wrapper = prog.contains("cz-ov") && sys::executable(&prog);
        if !wrapper && (env_ov.is_none() || !sys::executable(&prog)) {
            prog = "/usr/bin/ov".into();
            if !sys::executable(&prog) {
                prog = "/usr/bin/less".into();
            }
        }
        let caption = if caption.is_empty() { "[cz-term]".to_string() } else { caption };
        let argv: Vec<CString> = if wrapper {
            let mode = match self.prefs.ov_mode {
                1 => "--table",
                2 => "--raw",
                _ => "--cli",
            };
            ["cz-ov", "--no-quit", mode, "--caption", &caption].iter().map(cstr).collect()
        } else if prog.contains("/ov") {
            ["ov", "--quit-if-one-screen=false", "--caption", &caption].iter().map(cstr).collect()
        } else {
            ["less", "-R"].iter().map(cstr).collect()
        };
        let g = calc_geom(self.prefs.font, false, false);
        let spawn = Spawn {
            programs: vec![(cstr(&prog), argv)],
            env: child_env(),
            unset: child_unset(),
            chdir: None,
            stdin_fd: Some(fd.as_raw_fd()),
        };
        if let Some(pty) = Pty::spawn(g.cols, g.rows, (g.cw, g.ch), &spawn) {
            let mut term = Term::new(g.cols, g.rows);
            term.cell = (g.cw, g.ch);
            self.ov = Some(Overlay { pty, term });
        }
        drop(fd);
        true
    }

    fn save_and_resize(&mut self) {
        self.prefs.save();
        self.sync_live_geom();
    }

    fn toggle_setting(&mut self, sel: usize, dir: i8) {
        let step = |v: u8, n: u8| ((v + n) as i16 + dir as i16).rem_euclid(n as i16) as u8;
        match sel {
            0 => {
                self.prefs.chrome =
                    ChromeMode::from_index(step(self.prefs.chrome as u8, CHROME_COUNT));
                self.sync_live_geom();
            }
            1 => {
                self.prefs.auto_full_tui = !self.prefs.auto_full_tui;
                self.sync_live_geom();
            }
            2 => {
                self.prefs.font = Font::from_index(step(self.prefs.font as u8, prefs::FONT_COUNT));
                self.sync_live_geom();
            }
            3 => self.prefs.show_marks = !self.prefs.show_marks,
            4 => self.prefs.ov_mode = step(self.prefs.ov_mode, OV_PRESET_COUNT),
            5 => self.prefs.theme_pref = step(self.prefs.theme_pref, TPREF_COUNT),
            _ => {}
        }
        self.prefs.save();
    }

    fn deck_toggle(&mut self) {
        if self.deck.mode == Mode::Deck {
            self.leave_deck();
        } else {
            self.deck.mode = Mode::Deck;
            self.deck.focused = None;
            self.deck.clamp(&self.term, &self.prefs);
        }
    }

    fn leave_deck(&mut self) {
        self.deck.mode = Mode::Live;
        self.deck.scroll_off = 0;
        self.deck.focused = None;
    }

    fn deck_jump_prev(&mut self) {
        self.deck.mode = Mode::Deck;
        self.deck.focused = None;
        self.deck.jump_cmd(&self.term, &self.prefs, -1);
    }

    /// One key event from device `di`. Returns false to stop reading this device's
    /// events (after Ctrl/Opt+F10).
    fn handle_key(&mut self, di: usize, ev: KeyEvent, ext_on_desktop: &mut Option<bool>) -> bool {
        let is_keypad = self.inputs[di].is_keypad;
        let code = ev.code;
        if is_keypad && code == key::CZ_FN {
            self.mods.fn_layer = ev.value != 0;
        }
        if !is_keypad {
            if ev.value != 2 {
                if let Some(x) = &self.xkb {
                    x.update(code, ev.value != 0);
                }
            }
            if *ext_on_desktop.get_or_insert_with(input::ext_keyboards_on_desktop) {
                return true;
            }
            // AltGr picks a level; it is not Alt.
            if code == key::RIGHTALT && self.xkb.is_some() {
                return true;
            }
        }
        if ev.value == 0 {
            match code {
                key::LEFTSHIFT | key::RIGHTSHIFT => self.mods.shift = false,
                key::LEFTCTRL | key::RIGHTCTRL => self.mods.ctrl = false,
                key::LEFTALT | key::RIGHTALT => self.mods.alt = false,
                key::ESC => self.esc_down_at = None,
                _ => {}
            }
            if self.wake_swallow == Some(code) {
                self.wake_swallow = None;
                return true;
            }
        }
        if self.wake_swallow == Some(code) {
            return true;
        }
        if ev.value == 1 && sys::wake_backlight_if_off() {
            self.wake_swallow = Some(code);
            self.esc_down_at = None;
            self.dirty = true;
            return true;
        }
        match code {
            key::LEFTSHIFT | key::RIGHTSHIFT => {
                self.mods.shift = ev.value != 0;
                return true;
            }
            key::LEFTCTRL | key::RIGHTCTRL => {
                self.mods.ctrl = ev.value != 0;
                return true;
            }
            key::LEFTALT | key::RIGHTALT => {
                self.mods.alt = ev.value != 0;
                return true;
            }
            key::ESC => {
                if ev.value == 1 {
                    self.esc_down_at = Some(sys::monotonic());
                } else if ev.value == 0 {
                    self.esc_down_at = None;
                }
            }
            _ => {}
        }
        if ev.value != 1 && ev.value != 2 {
            return true;
        }
        let press = ev.value == 1;
        let mod_fn = self.mods.ctrl || self.mods.alt;

        if let Some(recent) = &mut self.recent {
            self.esc_down_at = None;
            match code {
                key::ESC => self.recent = None,
                key::UP => recent.move_by(-1),
                key::DOWN => recent.move_by(1),
                key::LEFT if press => recent.cycle(-1),
                key::RIGHT if press => recent.cycle(1),
                key::ENTER | key::KPENTER if press => {
                    self.wake_swallow = Some(code);
                    if let Some(value) = recent.value() {
                        self.pty.write(value.as_bytes());
                    }
                    self.recent = None;
                }
                _ => {}
            }
            self.dirty = true;
            return true;
        }
        if code == key::V
            && ((is_keypad && self.mods.fn_layer) || (self.mods.ctrl && self.mods.shift))
            && self.deck.mode == Mode::Live
            && self.ov.is_none()
        {
            self.recent = Some(cz_hub::recent::Recent::open());
            self.dirty = true;
            return true;
        }

        // Opt+Tab is czctl's: it opens the app switcher, which hides this terminal.
        // Programs do not get it, so `Tab` alone stays theirs.
        if code == key::TAB && self.mods.alt && !self.mods.ctrl {
            return true;
        }

        // Fn+U / Fn+I: czctl steps the backlight for these at all times, so they are
        // only kept from the program here (stepping too moved it two steps a press).
        if code == key::BRIGHTNESSDOWN || code == key::BRIGHTNESSUP {
            return true;
        }
        if mod_fn && press && code == key::F10 {
            match &self.ov {
                Some(ov) => ov.pty.signal(libc::SIGTERM, true),
                None => RUNNING.store(false, Ordering::SeqCst),
            }
            return false;
        }
        // With Chawan in front, ^F4..^F7 are Back, URL bar, link hints and web
        // search; ^F8 stays Help. The program is looked at again first, so a key
        // never goes to the shell Chawan has just handed back to.
        let browser_key: Option<&[u8]> = match code {
            key::F4 => Some(b","),
            key::F5 => Some(b"\x0c"),
            key::F6 => Some(b"f"),
            key::F7 => Some(b"\x0b"),
            _ => None,
        };
        if let Some(k) = browser_key.filter(|_| {
            mod_fn
                && press
                && self.deck.browser
                && self.deck.mode == Mode::Live
                && self.ov.is_none()
        }) {
            self.check_browser(true);
            if self.deck.browser {
                self.pty.write(k);
                return true;
            }
        }
        if mod_fn && press && matches!(code, key::F6 | key::F9 | key::F11 | key::F12) {
            self.prefs.font = match code {
                key::F11 => Font::Pf12,
                key::F12 => Font::Pf15,
                key::F9 => Font::Dense,
                _ => self.prefs.font.next(),
            };
            self.save_and_resize();
            self.resize_overlay();
            self.dirty = true;
            return true;
        }
        if mod_fn && press && code == key::F3 {
            self.prefs.theme_pref = (self.prefs.theme_pref + 1) % TPREF_COUNT;
            self.prefs.save();
            self.dirty = true;
            return true;
        }
        let sk = input::softkey_slot(code, is_keypad);

        if press && (code == key::HELP || (mod_fn && (code == key::F1 || code == key::F8))) {
            if self.deck.mode == Mode::Help {
                self.deck.mode = self.deck.prev_mode;
            } else {
                self.deck.prev_mode = self.deck.mode;
                self.deck.mode = Mode::Help;
                if self.ov.is_some() || self.term.in_alt {
                    self.deck.help_tab = 2;
                }
            }
            self.dirty = true;
            return true;
        }

        // 1. Quick Help and the toggles.
        if self.deck.mode == Mode::Help {
            self.help_key(code, press, mod_fn, sk);
            return true;
        }

        // 2. The ov overlay gets every other key.
        if let Some(ov) = &self.ov {
            let bytes = input::key_bytes(
                code,
                &self.mods,
                ov.term.app_cursor,
                is_keypad,
                &self.sym,
                self.xkb.as_ref(),
            );
            ov.pty.write(&bytes);
            return true;
        }

        // 2b. One-tap Fn media keys: Fn+Q DECK, Fn+W previous command, Fn+E ov.
        if press && !self.term.in_alt {
            match code {
                key::PLAYPAUSE => {
                    self.deck_toggle();
                    self.dirty = true;
                    return true;
                }
                key::PREVIOUSSONG => {
                    self.deck_jump_prev();
                    self.dirty = true;
                    return true;
                }
                key::NEXTSONG => {
                    if self.deck.mode == Mode::Deck {
                        self.deck.jump_cmd(&self.term, &self.prefs, 1);
                    } else {
                        self.open_overlay(self.mods.shift);
                    }
                    self.dirty = true;
                    return true;
                }
                _ => {}
            }
        }

        // 3. Ctrl/Opt + F2, F5, F4, F7.
        if mod_fn && press {
            match code {
                key::F2 => {
                    self.prefs.chrome = ChromeMode::from_index(self.prefs.chrome as u8 + 1);
                    self.save_and_resize();
                    self.dirty = true;
                    return true;
                }
                key::F5 => {
                    self.open_overlay(self.mods.shift);
                    self.dirty = true;
                    return true;
                }
                key::F4 if !self.term.in_alt => {
                    self.deck_jump_prev();
                    self.dirty = true;
                    return true;
                }
                key::F7 if !self.term.in_alt => {
                    self.deck_toggle();
                    self.dirty = true;
                    return true;
                }
                _ => {}
            }
        }

        // 4. DECK review.
        if self.deck.mode == Mode::Deck {
            self.deck_key(code, press, sk, is_keypad);
            return true;
        }

        // 5. Shift+PgUp enters DECK on the main screen.
        if !self.term.in_alt
            && self.mods.shift
            && !self.mods.ctrl
            && !self.mods.alt
            && code == key::PAGEUP
        {
            self.deck.mode = Mode::Deck;
            self.deck.scroll_off = (Deck::deck_geom_rows(&self.prefs) / 2).max(1);
            self.deck.clamp(&self.term, &self.prefs);
            self.dirty = true;
            return true;
        }

        // 6. Everything else goes to the program.
        let bytes = input::key_bytes(
            code,
            &self.mods,
            self.term.app_cursor,
            is_keypad,
            &self.sym,
            self.xkb.as_ref(),
        );
        self.pty.write(&bytes);
        true
    }

    fn help_key(&mut self, code: u16, press: bool, mod_fn: bool, sk: Option<usize>) {
        use key::*;
        if press && (matches!(code, ESC | Q | BACKSPACE) || (!mod_fn && sk == Some(4))) {
            self.deck.mode = self.deck.prev_mode;
            self.dirty = true;
            return;
        }
        if press && !mod_fn {
            if let Some(s @ 0..=2) = sk {
                self.deck.help_tab = s;
                self.dirty = true;
                return;
            }
            if sk == Some(3) {
                // ->OV All; with nothing to export, Help stays open.
                let prev = self.deck.prev_mode;
                let mode = std::mem::replace(&mut self.deck.mode, prev);
                if self.ov.is_none() && !self.open_overlay(true) {
                    self.deck.mode = mode;
                }
                self.dirty = true;
                return;
            }
        }
        if self.deck.help_tab == 0 {
            if matches!(code, UP | K | W | F) {
                self.deck.help_sel = (self.deck.help_sel + 5) % 6;
                self.dirty = true;
            } else if matches!(code, DOWN | J | S | X) {
                self.deck.help_sel = (self.deck.help_sel + 1) % 6;
                self.dirty = true;
            } else if press && matches!(code, LEFT | H | A | Z) {
                self.toggle_setting(self.deck.help_sel, -1);
                if self.deck.help_sel == 2 {
                    self.resize_overlay();
                }
                self.dirty = true;
            } else if press && matches!(code, RIGHT | L | D | C | ENTER | KPENTER | SPACE) {
                self.toggle_setting(self.deck.help_sel, 1);
                if self.deck.help_sel == 2 {
                    self.resize_overlay();
                }
                self.dirty = true;
            }
        } else if press && matches!(code, LEFT | RIGHT | TAB) {
            let step = if code == LEFT { 2 } else { 1 };
            self.deck.help_tab = (self.deck.help_tab + step) % 3;
            self.dirty = true;
        }
    }

    fn deck_key(&mut self, code: u16, press: bool, sk: Option<usize>, is_keypad: bool) {
        use key::*;
        let half = (Deck::deck_geom_rows(&self.prefs) / 2).max(1) as isize;
        let ascii = input::ascii_of(code, self.mods.shift, is_keypad, &self.sym).unwrap_or(0);
        let (t, p) = (&self.term, &self.prefs);
        let d = &mut self.deck;
        self.dirty = true;
        if press && (sk == Some(4) || matches!(code, ESC | Q | BACKSPACE)) {
            d.mode = Mode::Live;
            d.scroll_off = 0;
            d.focused = None;
        } else if press && (sk == Some(0) || ascii == b'[' || code == P) {
            d.jump_cmd(t, p, -1);
        } else if press && (sk == Some(1) || ascii == b']' || code == N) {
            d.jump_cmd(t, p, 1);
        } else if press && (sk == Some(2) || matches!(code, ENTER | KPENTER | O)) {
            let all = self.mods.shift || ascii == b'O';
            self.open_overlay(all);
        } else if press && (sk == Some(3) || ascii == b'w' || ascii == b'W') {
            d.unwrap = !d.unwrap;
            if !d.unwrap {
                d.pan_x = 0;
            }
        } else if press && (ascii == b'?' || ascii == b'/' || code == F1) {
            d.prev_mode = Mode::Deck;
            d.mode = Mode::Help;
        } else if press && (ascii == b'v' || ascii == b'V') {
            self.prefs.font = self.prefs.font.next();
            self.save_and_resize();
            self.deck.clamp(&self.term, &self.prefs);
        } else if matches!(code, UP | K | F) {
            d.focused = None;
            d.scroll_by(t, p, 1);
        } else if matches!(code, DOWN | J | S | X) {
            d.focused = None;
            d.scroll_by(t, p, -1);
        } else if matches!(code, LEFT | H | A | Z) {
            if d.unwrap {
                d.pan_by(t, p, if self.mods.shift { -16 } else { -4 });
            } else {
                d.focused = None;
                d.scroll_by(t, p, half);
            }
        } else if matches!(code, RIGHT | L | D | C) {
            if d.unwrap {
                d.pan_by(t, p, if self.mods.shift { 16 } else { 4 });
            } else {
                d.focused = None;
                d.scroll_by(t, p, -half);
            }
        } else if matches!(code, PAGEUP | U | B) {
            d.focused = None;
            d.scroll_by(t, p, half);
        } else if matches!(code, PAGEDOWN | SPACE) {
            d.focused = None;
            d.scroll_by(t, p, -half);
        } else if code == HOME || ascii == b'g' || ascii == b'0' {
            if ascii == b'0' && d.unwrap {
                d.pan_x = 0;
            } else {
                d.go_top(t, p);
            }
        } else if code == END || ascii == b'G' {
            d.focused = None;
            d.scroll_off = 0;
        } else {
            self.dirty = false;
        }
    }
}

fn main() {
    // SAFETY: the handlers only store to atomics.
    unsafe {
        libc::signal(libc::SIGINT, on_stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGCHLD, on_child as *const () as libc::sighandler_t);
        libc::signal(libc::SIGUSR1, on_hide as *const () as libc::sighandler_t);
        libc::signal(libc::SIGUSR2, on_show as *const () as libc::sighandler_t);
    }
    let args = match parse_args(std::env::args_os().skip(1).collect()) {
        Ok(a) => a,
        Err(code) => std::process::exit(code),
    };
    let explicit_cmd = !args.cmd.is_empty();
    let mut prefs = Prefs::load(args.font, explicit_cmd);
    if args.font_set {
        prefs.font = args.font;
    }
    if let Some(c) = args.chrome {
        prefs.chrome = c;
    }
    let sys_theme = prefs::system_theme();

    if let Ok(path) = std::env::var("CZ_DUMP_PPM") {
        std::process::exit(dump_demo(&path, &prefs, theme::from_pref(prefs.theme_pref, sys_theme)));
    }
    std::process::exit(run(args, prefs, sys_theme));
}

fn run(args: Args, prefs: Prefs, sys_theme: Theme) -> i32 {
    let g = prefs.live_geom(false);
    let mut programs = Vec::new();
    if explicit(&args) {
        let argv: Vec<CString> = args.cmd.iter().map(|a| cstr(a.as_bytes())).collect();
        programs.push((argv[0].clone(), argv));
    } else {
        let sh = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/usr/bin/zsh".into());
        if sys::executable(&sh) {
            programs.push((cstr(&sh), vec![cstr(&sh), cstr("-l")]));
        }
        programs.push((cstr("/bin/bash"), vec![cstr("bash"), cstr("-l")]));
    }
    let chdir = if args.keep_cwd {
        None
    } else {
        Some(prefs::user_home().map_or_else(|| cstr("/"), |h| cstr(h.as_os_str().as_bytes())))
    };
    let spawn = Spawn { programs, env: child_env(), unset: child_unset(), chdir, stdin_fd: None };
    let Some(pty) = Pty::spawn(g.cols, g.rows, (g.cw, g.ch), &spawn) else { return 1 };

    let inputs = input::open_inputs();
    let (shift, ctrl, alt) = input::sync_modifiers(&inputs);
    let (battery, charging) = sys::battery();
    let mut term = Term::new(g.cols, g.rows);
    term.cell = (g.cw, g.ch);
    let mut app = App {
        term,
        colors_of: None,
        pty_dims: (g.cols, g.rows, (g.cw, g.ch)),
        fg_checked: 0.0,
        prefs,
        deck: Deck { battery, charging, ..Deck::default() },
        sys_theme,
        pty,
        ov: None,
        recent: None,
        inputs,
        sym: input::keypad_sym_map(),
        xkb: Xkb::load(),
        mods: Mods { shift, ctrl, alt, fn_layer: false },
        esc_down_at: None,
        wake_swallow: None,
        hidden: false,
        dirty: true,
    };
    // Gives the grid its alternate-screen size before the first output.
    app.sync_live_geom();

    // Wait up to 380 ms for the shell's first prompt before taking the LCD, so czctl's
    // spinner stays up instead of an empty grid flashing.
    let deadline = sys::monotonic() + 0.38;
    while !CHILD_EXITED.load(Ordering::SeqCst) && !app.term.has_visible_content() {
        let rem = deadline - sys::monotonic();
        if rem <= 0.0 || !poll_one(app.pty.master.as_raw_fd(), ((rem * 1000.0) as i32).max(1)) {
            break;
        }
        let open = app.drain_main();
        if app.term.alt_changed {
            app.term.alt_changed = false;
            app.sync_live_geom();
        }
        // Stop when the PTY closed with nothing left to read.
        if open.is_none() {
            break;
        }
    }
    // The rest of a two-line prompt.
    if !CHILD_EXITED.load(Ordering::SeqCst)
        && app.term.has_visible_content()
        && poll_one(app.pty.master.as_raw_fd(), 16)
    {
        app.drain_main();
        if app.term.alt_changed {
            app.term.alt_changed = false;
            app.sync_live_geom();
        }
    }

    let Some(mut fb) = Framebuffer::open() else {
        eprintln!("cz-term: cannot open /dev/fb_lcd");
        app.pty.signal(libc::SIGHUP, false);
        return 1;
    };
    let mut canvas = Canvas::default();
    let mut last_theme_check = sys::monotonic();
    let mut last_hw_poll = sys::monotonic();
    let mut main_dead = false;

    while RUNNING.load(Ordering::SeqCst) && !main_dead {
        if CHILD_EXITED.swap(false, Ordering::SeqCst) {
            for pid in sys::reap() {
                if pid == app.pty.pid {
                    main_dead = true;
                } else if app.ov.as_ref().is_some_and(|o| o.pty.pid == pid) {
                    app.close_overlay();
                }
            }
            if main_dead {
                break;
            }
        }
        if HIDE.swap(false, Ordering::SeqCst) {
            app.hidden = true;
            app.recent = None;
            app.esc_down_at = None;
        }
        if SHOW.swap(false, Ordering::SeqCst) {
            app.show_again();
        }
        let now = sys::monotonic();
        if now - last_theme_check >= 1.5 {
            last_theme_check = now;
            let before = app.theme();
            app.sys_theme = prefs::system_theme();
            if app.theme() != before {
                app.dirty = true;
            }
        }
        if now - last_hw_poll >= 10.0 {
            last_hw_poll = now;
            let (b, c) = sys::battery();
            if b != app.deck.battery || c != app.deck.charging {
                app.deck.battery = b;
                app.deck.charging = c;
                if app.deck.mode == Mode::Deck || app.prefs.chrome == ChromeMode::Bars {
                    app.dirty = true;
                }
            }
        }

        if app.dirty && !app.hidden {
            let th = app.theme();
            if let Some(recent) = &app.recent {
                canvas.recent_modal(recent, th);
            } else if app.deck.mode == Mode::Help {
                canvas.help_modal(&app.prefs, &app.deck, th);
            } else if let Some(ov) = &app.ov {
                canvas.render_overlay(&ov.term, &app.prefs, th);
            } else {
                canvas.render_ui(&app.term, &app.prefs, &app.deck, th, sys::local_hm());
            }
            fb.blit(&canvas.buf);
            app.dirty = false;
        }

        let mut fds =
            vec![libc::pollfd { fd: app.pty.master.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        let ov_idx = app.ov.as_ref().map(|ov| {
            fds.push(libc::pollfd {
                fd: ov.pty.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            fds.len() - 1
        });
        let in_base = fds.len();
        for d in &app.inputs {
            fds.push(libc::pollfd { fd: d.fd(), events: libc::POLLIN, revents: 0 });
        }
        // SAFETY: fds is a valid array of pollfd for the duration of the call.
        let prc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 40) };

        if let Some(t0) = app.esc_down_at {
            if sys::monotonic() - t0 >= 1.2 {
                app.esc_down_at = None;
                match &app.ov {
                    Some(ov) => ov.pty.signal(libc::SIGTERM, true),
                    None => break,
                }
            }
        }
        if app.deck.browser {
            app.check_browser(false);
        }
        if prc <= 0 {
            continue;
        }

        let ready = |i: usize| fds[i].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
        let hangup = |i: usize| fds[i].revents & (libc::POLLHUP | libc::POLLERR) != 0;

        if ready(0) {
            let prev_sb = app.term.sb_count();
            let mut got = app.drain_main() == Some(true);
            if app.term.alt_changed {
                app.term.alt_changed = false;
                if app.term.in_alt && app.deck.mode == Mode::Deck {
                    app.deck.mode = Mode::Live;
                    app.deck.scroll_off = 0;
                }
                app.sync_live_geom();
                got = true;
            }
            if got {
                // While scrolled back, new output must not move the view.
                if app.deck.mode == Mode::Deck
                    && app.deck.scroll_off > 0
                    && app.term.sb_count() > prev_sb
                {
                    app.deck.scroll_off += app.term.sb_count() - prev_sb;
                    app.deck.clamp(&app.term, &app.prefs);
                }
                if app.ov.is_none() {
                    app.dirty = true;
                }
            }
            if hangup(0) && !got {
                break;
            }
        }

        if let Some(i) = ov_idx.filter(|&i| ready(i)) {
            let mut buf = Vec::new();
            let got =
                app.ov.as_ref().and_then(|ov| ov.pty.read_all(&mut buf)).is_some_and(|n| n > 0);
            if let Some(ov) = &mut app.ov {
                ov.term.feed(&buf);
                if !ov.term.replies.is_empty() {
                    ov.pty.write(&ov.term.replies);
                    ov.term.replies.clear();
                }
            }
            if got {
                app.dirty = true;
            }
            if hangup(i) && !got {
                if let Some(ov) = &app.ov {
                    // SAFETY: waitpid on our own child, without blocking.
                    unsafe { libc::waitpid(ov.pty.pid, std::ptr::null_mut(), libc::WNOHANG) };
                }
                app.close_overlay();
            }
        }

        let mut ext_on_desktop = None;
        for di in 0..app.inputs.len() {
            if fds[in_base + di].revents & libc::POLLIN == 0 {
                continue;
            }
            let keys = app.inputs[di].read_keys();
            if app.hidden {
                continue;
            }
            for ev in keys {
                if !app.handle_key(di, ev, &mut ext_on_desktop) {
                    break;
                }
            }
        }
    }

    if let Some(ov) = app.ov.take() {
        ov.pty.signal(libc::SIGHUP, true);
        // SAFETY: waitpid on our own child, without blocking.
        unsafe { libc::waitpid(ov.pty.pid, std::ptr::null_mut(), libc::WNOHANG) };
    }
    app.pty.signal(libc::SIGHUP, false);
    // SAFETY: as above.
    unsafe { libc::waitpid(app.pty.pid, std::ptr::null_mut(), libc::WNOHANG) };
    0
}

fn explicit(a: &Args) -> bool {
    !a.cmd.is_empty()
}

/// Waits up to `ms` for input on `fd`; true when it is readable or closed.
fn poll_one(fd: libc::c_int, ms: i32) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    let rc = unsafe { libc::poll(&mut p, 1, ms) };
    rc > 0 && p.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
}

#[allow(dead_code)]
const _: () = assert!(MAX_ROWS < SB_CAP);

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Args {
        parse_args(a.iter().map(OsString::from).collect()).unwrap_or_else(|_| panic!("exit"))
    }

    #[test]
    fn flags_then_command() {
        let a = args(&["--80", "--bars", "htop", "-d", "5"]);
        assert_eq!((a.font, a.font_set, a.chrome), (Font::Dense, true, Some(ChromeMode::Bars)));
        assert_eq!(a.cmd, ["htop", "-d", "5"].map(OsString::from));
        let b = args(&["--", "--weird"]);
        assert_eq!(b.cmd, ["--weird"].map(OsString::from));
        let c = args(&["-x", "y"]);
        assert_eq!(c.cmd, ["-x", "y"].map(OsString::from));
        assert!(args(&[]).cmd.is_empty());
    }

    #[test]
    fn demo_frames_have_the_ppm_size() {
        let prefs = Prefs::defaults(Font::Pf12, false);
        for mode in ["live", "deck", "help", "help1", "help2"] {
            let mut t = Term::new(53, 13);
            t.feed(DEMO.as_bytes());
            let mut d = Deck::default();
            if mode == "deck" {
                d.mode = Mode::Deck;
                d.jump_cmd(&t, &prefs, -1);
            } else if mode.starts_with("help") {
                d.mode = Mode::Help;
                d.help_tab = mode.strip_prefix("help").and_then(|n| n.parse().ok()).unwrap_or(0);
            }
            let mut c = Canvas::default();
            c.render_ui(&t, &prefs, &d, Theme::KaliDark, (12, 34));
            assert_eq!(c.to_ppm().len(), 163215);
        }
    }
}
