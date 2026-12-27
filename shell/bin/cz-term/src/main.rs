//! cz-term: a ProFont framebuffer terminal for the CardputerZero's 320x170 LCD, with
//! OSC 133 command marks, DECK scrollback review, Quick Help, and an embedded `ov`
//! pager. It draws straight to `/dev/fb_lcd` and reads the keyboards from evdev.
//!
//! Live shortcuts (`Fn` is sticky; pair it with Ctrl or Alt, and `1..0/O/P` are F1..F12):
//! Fn+H help; Fn+Q/W/E DECK, previous command, ov; Ctrl/Alt+F4 DECK at the previous
//! command, F5 ov, F6 font, F7 DECK, F1/F8 help, F2 bars, F3 theme, F9/F11/F12 fonts,
//! F10 closes ov or exits, and holding Esc exits from anywhere. Fn+T opens another
//! shell session and Fn+G picks one; with `zmx` installed they keep running after the
//! terminal exits.

mod deck;
mod fonts;
mod gfx;
mod glyphs;
mod input;
mod marks;
mod prefs;
mod reflow;
mod render;
mod save;
mod sessions;
mod sixel;
mod sys;
mod term;
mod theme;
mod tx;
mod uifont;

use std::ffi::{CString, OsString};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};

use deck::{
    export_cmd_or_all, help_softkey, Deck, HelpKey, Mode, HELP_KEYS, HELP_OV, HELP_TABS,
    HELP_TOGGLES,
};
use input::{key, EscKey, Inputs, KeyEvent, KeyRepeat, Mods, Xkb, SYM_MAX};
use prefs::{calc_geom, ChromeMode, Font, Prefs, CHROME_COUNT, OV_PRESET_COUNT};
use render::Canvas;
use sessions::{Live, Picker, Session, MAX_SESSIONS};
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
Fn+T  New session     Ctrl+Shift+T on an external keyboard\n\
Fn+G  Session list    Ctrl+Shift+G on an external keyboard\n\
Fn+V  Recent values   Ctrl+Shift+V on an external keyboard\n\
Fn+H  Help            Ctrl+F8 on an external keyboard\n\
Ctrl/Alt+F4..F8  Previous command, ov, font, DECK, help\n\
Ctrl/Alt+F2      Toggle bars\n\
Ctrl/Alt+F10     Close ov or exit the terminal\n\
Hold Esc         Exit the terminal";

/// How long Esc is held to leave the terminal, in seconds. Read at each press, so a
/// terminal brought back from the switcher follows a new choice.
fn esc_hold() -> f64 {
    let text = prefs::czctl_file(cz_hub::esc_hold::PREF)
        .and_then(|path| std::fs::read_to_string(path).ok());
    f64::from(cz_hub::esc_hold::parse(text.as_deref())) / 1000.0
}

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

/// `CZ_DUMP_PPM=path [CZ_DUMP_MODE=live|deck|help|help1|help2|sessions] [CZ_DUMP_INPUT=file]`
/// (`help` the terminal's keys, `help1` ov's, `help2` the toggles):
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
    let mut d = Deck { battery, charging, clock: sys::clock(), ..Deck::default() };
    match std::env::var("CZ_DUMP_MODE").as_deref() {
        Ok("deck") => {
            d.mode = Mode::Deck;
            d.jump_cmd(&t, prefs, -1);
        }
        Ok("help") => d.mode = Mode::Help,
        Ok("help1") => (d.mode, d.help_tab) = (Mode::Help, HELP_OV),
        Ok("help2") => (d.mode, d.help_tab) = (Mode::Help, HELP_TOGGLES),
        _ => {}
    }
    let mut c = Canvas::default();
    if std::env::var("CZ_DUMP_MODE").as_deref() == Ok("sessions") {
        demo_sessions(&mut c, &t, th);
    } else {
        c.render_ui(&t, prefs, &d, th);
    }
    if std::fs::write(path, c.to_ppm()).is_ok() {
        0
    } else {
        1
    }
}

fn demo_sessions(c: &mut Canvas, t: &Term, th: Theme) {
    use sessions::{Row, State};
    let row =
        |folder: &str, what: &str, state| Row { folder: folder.into(), what: what.into(), state };
    let rows = [
        sessions::row(None, Some(t)),
        row("~/engagements/acme/scans", "nmap -sV -p- 10.55.0.0/24", State::Running),
        row("/etc/NetworkManager", "grep -r wpa .", State::Exit(2)),
        row("~", "", State::Idle),
    ];
    c.session_modal(&Picker { sel: 1, confirm: false }, &rows, "term2", 0, th);
}

struct Overlay {
    pty: Pty,
    term: Term,
}

/// Where keys go: the PTY's child, the mode, and whether `ov` or a list is open.
type Focus = (libc::pid_t, Mode, bool, bool);

struct App {
    recent: Option<cz_hub::recent::Recent>,
    recent_qr: Option<render::PhoneQr>,
    save_notice: Option<(f64, String)>,
    saving: Option<save::Saving>,
    session_log: save::SessionLogger,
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
    inputs: Inputs,
    sym: [u8; SYM_MAX],
    xkb: Option<Xkb>,
    /// The shell sessions, oldest first; none when the terminal runs one given command.
    sessions: Vec<Session>,
    /// The session whose `term` and `pty` are the ones above.
    cur: usize,
    /// The session before this one, which the picker opens on.
    prev: Option<String>,
    zmx: bool,
    picker: Option<Picker>,
    started: f64,
    mods: Mods,
    esc: EscKey,
    repeat: KeyRepeat<Focus>,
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

    /// Every PTY to poll: the one on the screen, the overlay's, then the parked sessions'.
    fn ptys(&mut self) -> impl Iterator<Item = &mut Pty> {
        let parked = self.sessions.iter_mut().filter_map(|s| s.parked.as_mut());
        std::iter::once(&mut self.pty)
            .chain(self.ov.as_mut().map(|ov| &mut ov.pty))
            .chain(parked.map(|l| &mut l.pty))
    }

    /// Notices Chawan coming to the front or leaving it. Output is checked at
    /// most every 250 ms, and always before a screen switch, so the size is
    /// right from the program's first query.
    fn sync_browser(&mut self, out: &[u8]) {
        let switch = out.windows(7).any(|w| w == b"\x1b[?1049" || w == b"\x1b[?1047");
        self.check_browser(switch);
    }

    /// The name of the program in front. Inside `zmx` the PTY here only has the `zmx`
    /// client on it, so the session's shell is asked.
    fn foreground(&self) -> Option<String> {
        match self.sessions.get(self.cur).filter(|s| s.kept) {
            Some(s) => s.shell.and_then(sys::foreground_of).map(|(_, name)| name),
            None => self.pty.foreground(),
        }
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
        // A session that has just started did not have its shell's pid yet.
        if self.sessions.get(self.cur).is_some_and(|s| s.kept && s.shell.is_none()) {
            self.refresh_sessions();
        }
        let browser = self.foreground().as_deref() == Some("cha");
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
            let shell = self.sessions.get(self.cur).map_or(Some(self.pty.pid), |s| s.shell);
            save::note_folder(&mut self.term, shell);
            self.session_log.log_completed(&mut self.term);
            self.pty.reply(&mut self.term.replies);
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
        self.deck.resize(&mut self.term, &self.prefs, (g.cols, g.rows));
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
        for d in &mut self.inputs.devs {
            d.read_keys();
        }
        (self.mods.shift, self.mods.ctrl, self.mods.alt) = input::sync_modifiers(&self.inputs.devs);
        self.esc.cancel();
        self.wake_swallow = None;
        self.dirty = true;
    }

    /// Device `di` was unplugged, so the keys that were down on it never come up.
    fn device_gone(&mut self, di: usize) {
        self.repeat.device_gone(di);
        self.esc.cancel();
        self.wake_swallow = None;
        (self.mods.shift, self.mods.ctrl, self.mods.alt) = input::sync_modifiers(&self.inputs.devs);
        self.mods.fn_layer &= self.inputs.devs.iter().any(|d| d.is_keypad);
        if let Some(x) = &self.xkb {
            x.release_modifiers();
        }
    }

    fn close_overlay(&mut self) {
        self.ov = None;
        (self.mods.shift, self.mods.ctrl, self.mods.alt) = input::sync_modifiers(&self.inputs.devs);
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

    fn refresh_sessions(&mut self) {
        if self.zmx && !self.sessions.is_empty() {
            if let Some(infos) = sessions::list() {
                self.merge_sessions(&infos);
            }
        }
        self.show_session_count();
    }

    fn merge_sessions(&mut self, infos: &[sessions::Info]) {
        let now = sys::monotonic();
        for i in infos {
            let Some(at) = self.sessions.iter().position(|s| s.name == i.name) else {
                self.sessions.push(Session::new(i.name.clone(), Some(i.shell), true));
                continue;
            };
            let s = &mut self.sessions[at];
            s.shell = Some(i.shell);
            // `zmx attach` typed in a session moves its client to another one. Then the
            // screen here is not this session's any more: attach again when it is picked.
            if i.clients == 0 && s.parked.as_ref().is_some_and(|l| now - l.started > 2.0) {
                if let Some(l) = s.parked.take() {
                    l.pty.signal(libc::SIGHUP, false);
                }
            }
        }
        for at in (0..self.sessions.len()).rev() {
            let s = &self.sessions[at];
            let gone = at != self.cur && s.kept && s.parked.is_none();
            if gone && !infos.iter().any(|i| i.name == s.name) {
                self.remove_session(at);
            }
        }
    }

    fn remove_session(&mut self, at: usize) {
        self.sessions.remove(at);
        if at < self.cur {
            self.cur -= 1;
        }
        if let Some(p) = &mut self.picker {
            p.confirm = false;
            if at < p.sel || p.sel >= self.sessions.len() {
                p.sel = p.sel.saturating_sub(1);
            }
        }
        self.show_session_count();
    }

    fn show_session_count(&mut self) {
        let session = (self.cur + 1, self.sessions.len());
        if self.deck.session != session {
            self.deck.session = session;
            self.dirty = true;
        }
    }

    fn swap_live(&mut self, live: &mut Live) {
        std::mem::swap(&mut self.term, &mut live.term);
        std::mem::swap(&mut self.pty, &mut live.pty);
        std::mem::swap(&mut self.pty_dims, &mut live.pty_dims);
        std::mem::swap(&mut self.colors_of, &mut live.colors_of);
        std::mem::swap(&mut self.started, &mut live.started);
    }

    fn session_changed(&mut self) {
        self.leave_deck();
        self.deck.browser = false;
        self.fg_checked = 0.0;
        self.term.alt_changed = false;
        self.sync_colors();
        self.sync_live_geom();
        self.check_browser(true);
        self.show_session_count();
        self.share_image_memory();
        if let Some(s) = self.sessions.get(self.cur).filter(|s| s.kept) {
            sessions::save_last(&s.name);
        }
        self.dirty = true;
    }

    fn attach(&mut self, at: usize) -> bool {
        if at == self.cur || self.sessions[at].parked.is_some() {
            return true;
        }
        let g = self.prefs.live_geom(false);
        let spawn = session_spawn(&self.sessions[at].name, true, false, home_dir());
        self.sessions[at].parked = open_live(&g, &spawn).map(Box::new);
        self.sessions[at].parked.is_some()
    }

    fn switch_to(&mut self, at: usize) {
        if at == self.cur || at >= self.sessions.len() || !self.attach(at) {
            return;
        }
        let Some(mut live) = self.sessions[at].parked.take() else { return };
        self.swap_live(&mut live);
        self.prev = Some(self.sessions[self.cur].name.clone());
        self.sessions[self.cur].parked = Some(live);
        self.cur = at;
        self.session_changed();
    }

    fn new_session(&mut self) {
        self.refresh_sessions();
        if self.sessions.iter().filter(|s| !s.kept || sessions::is_ours(&s.name)).count()
            >= MAX_SESSIONS
        {
            self.open_picker();
            return;
        }
        let name = sessions::free_name(self.sessions.iter().map(|s| s.name.as_str()));
        let g = self.prefs.live_geom(false);
        let spawn = session_spawn(&name, self.zmx, true, home_dir());
        let Some(live) = open_live(&g, &spawn) else { return };
        let shell = (!self.zmx).then_some(live.pty.pid);
        let mut s = Session::new(name, shell, self.zmx);
        s.parked = Some(Box::new(live));
        self.sessions.push(s);
        self.switch_to(self.sessions.len() - 1);
    }

    fn open_picker(&mut self) {
        self.refresh_sessions();
        let prev = self.prev.as_ref();
        let sel = self.sessions.iter().position(|s| Some(&s.name) == prev).unwrap_or(self.cur);
        self.picker = Some(Picker { sel, confirm: false });
        self.dirty = true;
    }

    fn picker_key(&mut self, code: u16, press: bool) {
        use key::*;
        let count = self.sessions.len();
        let Some(p) = &mut self.picker else { return };
        self.dirty = true;
        let confirmed = std::mem::take(&mut p.confirm);
        match code {
            UP | K | F | W => p.move_by(-1, count),
            DOWN | J | S | X => p.move_by(1, count),
            PAGEUP => p.sel = p.sel.saturating_sub(sessions::PICKER_ROWS),
            PAGEDOWN => p.sel = (p.sel + sessions::PICKER_ROWS).min(count.saturating_sub(1)),
            HOME => p.sel = 0,
            END => p.sel = count.saturating_sub(1),
            G if press => p.move_by(1, count),
            BACKSPACE | DELETE if press => {
                if confirmed {
                    let at = p.sel;
                    self.end_session(at);
                } else {
                    p.confirm = true;
                }
            }
            // While it asks, every other key only takes the question back.
            _ if confirmed || !press => p.confirm = confirmed && !press,
            N1..=N9 if usize::from(code - N1) < count => {
                self.wake_swallow = Some(code);
                self.picker = None;
                self.switch_to(usize::from(code - N1));
            }
            ENTER | KPENTER => {
                self.wake_swallow = Some(code);
                let at = p.sel;
                self.picker = None;
                self.switch_to(at);
            }
            T | N => {
                self.wake_swallow = Some(code);
                self.picker = None;
                self.new_session();
            }
            ESC | Q => {
                self.wake_swallow = Some(code);
                self.picker = None;
            }
            _ => {}
        }
    }

    /// Ends a session from the picker. Its client leaves next, and `client_gone` then
    /// takes it off the list.
    fn end_session(&mut self, at: usize) {
        let Some(s) = self.sessions.get_mut(at) else { return };
        s.ending = true;
        if s.kept {
            sessions::kill(&s.name);
            if at != self.cur && s.parked.is_none() {
                self.remove_session(at);
            }
        } else {
            let pty = s.parked.as_ref().map_or(&self.pty, |l| &l.pty);
            pty.signal(libc::SIGHUP, true);
        }
    }

    /// The session's PTY has closed. A session in `zmx` whose shell still runs was only
    /// detached, from here or over SSH.
    fn detached(&self, at: usize) -> bool {
        let s = &self.sessions[at];
        s.kept && !s.ending && s.shell.is_some_and(sys::alive)
    }

    /// The PTY child `pid` is gone. Returns false when the terminal has nothing left
    /// to show.
    fn client_gone(&mut self, pid: libc::pid_t) -> bool {
        if pid != self.pty.pid {
            let at = self
                .sessions
                .iter()
                .position(|s| s.parked.as_ref().is_some_and(|l| l.pty.pid == pid));
            if let Some(at) = at {
                if self.detached(at) {
                    self.sessions[at].parked = None;
                } else {
                    self.remove_session(at);
                }
                self.dirty = true;
            }
            return true;
        }
        if self.sessions.is_empty() || self.detached(self.cur) {
            return false;
        }
        // `zmx` could not open it, such as one from before an update. A plain shell is
        // better than a terminal that closes at once.
        let s = &self.sessions[self.cur];
        if s.kept && !s.ending && sys::monotonic() - self.started < 1.0 {
            self.zmx = false;
            let name = sessions::free_name(self.sessions.iter().map(|s| s.name.as_str()));
            let g = self.prefs.live_geom(false);
            let Some(mut live) = open_live(&g, &session_spawn(&name, false, true, home_dir()))
            else {
                return false;
            };
            self.swap_live(&mut live);
            self.sessions[self.cur] = Session::new(name, Some(self.pty.pid), false);
            self.session_changed();
            return true;
        }
        let old = self.cur;
        let others = || (0..self.sessions.len()).rev().filter(|&i| i != old);
        let next = others()
            .find(|&i| Some(&self.sessions[i].name) == self.prev.as_ref())
            .or_else(|| others().find(|&i| self.sessions[i].parked.is_some()))
            .or_else(|| others().find(|&i| sessions::is_ours(&self.sessions[i].name)));
        let Some(next) = next.filter(|&i| self.attach(i)) else { return false };
        let Some(mut live) = self.sessions[next].parked.take() else { return false };
        self.swap_live(&mut live);
        self.cur = next;
        self.prev = None;
        self.remove_session(old);
        self.session_changed();
        true
    }

    /// Output of a session that is not on the screen, by its PTY child. False when its
    /// PTY is closed.
    fn drain_parked(&mut self, pid: libc::pid_t) -> bool {
        let mut parked =
            self.sessions.iter_mut().filter_map(|s| Some((s.shell, s.parked.as_mut()?)));
        let Some((shell, live)) = parked.find(|(_, l)| l.pty.pid == pid) else { return true };
        let mut buf = Vec::new();
        let open = live.pty.read_all(&mut buf).is_some();
        if !buf.is_empty() {
            live.term.feed(&buf);
            save::note_folder(&mut live.term, shell);
            self.session_log.log_completed(&mut live.term);
            live.pty.reply(&mut live.term.replies);
            self.share_image_memory();
        }
        open
    }

    /// All sessions together keep to the pixel memory one terminal may use. The ones
    /// that are not on the screen give up theirs first.
    fn share_image_memory(&mut self) {
        let mut left = gfx::MAX_TOTAL_BYTES.saturating_sub(self.term.gfx.bytes());
        for live in self.sessions.iter_mut().filter_map(|s| s.parked.as_mut()) {
            live.term.gfx.shrink_to(left);
            left -= live.term.gfx.bytes().min(left);
        }
    }

    fn session_rows(&self) -> Vec<sessions::Row> {
        let row = |(i, s): (usize, &Session)| {
            let parked = s.parked.as_ref().map(|l| &l.term);
            sessions::row(s.shell, if i == self.cur { Some(&self.term) } else { parked })
        };
        self.sessions.iter().enumerate().map(row).collect()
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

    fn send_tapped_esc(&mut self) {
        let bytes = self.esc.tapped();
        self.ov.as_mut().map_or(&mut self.pty, |ov| &mut ov.pty).write(&bytes);
    }

    fn focus(&self) -> Focus {
        let modal = self.picker.is_some() || self.recent.is_some();
        (self.pty.pid, self.deck.mode, self.ov.is_some(), modal)
    }

    /// False for a repeat that has nowhere to go any more.
    fn track_held(&mut self, di: usize, ev: KeyEvent) -> bool {
        let focus = self.focus();
        match ev.value {
            0 => self.repeat.release(di, ev.code),
            1 => {
                let by_kernel = self.inputs.devs[di].kernel_repeats;
                self.repeat.press(di, ev.code, focus, by_kernel, sys::monotonic());
            }
            _ => return self.repeat.is_held_in(di, ev.code, focus),
        }
        true
    }

    /// One key event from device `di`. Returns false to stop reading this device's
    /// events (after Ctrl/Alt+F10).
    fn handle_key(&mut self, di: usize, ev: KeyEvent, ext_on_desktop: &mut Option<bool>) -> bool {
        let is_keypad = self.inputs.devs[di].is_keypad;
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
                key::ESC => self.send_tapped_esc(),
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
            self.esc.cancel();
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
            key::ESC if ev.value == 1 => self.esc.press(sys::monotonic(), esc_hold()),
            _ if ev.value == 1 => self.send_tapped_esc(),
            _ => {}
        }
        if ev.value != 1 && ev.value != 2 {
            return true;
        }
        let press = ev.value == 1;
        let mod_fn = self.mods.ctrl || self.mods.alt;
        // The shortcuts act once, and their repeats are not for the program.
        if mod_fn && !press && matches!(code, key::F1..=key::F10 | key::F11 | key::F12) {
            return true;
        }

        if self.recent_qr.is_some() {
            if press && matches!(code, key::Q | key::ESC | key::BACKSPACE) {
                self.recent_qr = None;
                self.dirty = true;
            }
            return true;
        }
        if let Some(recent) = &mut self.recent {
            match code {
                key::Q if press => self.recent_qr = recent.value().map(render::phone_qr),
                key::ESC => self.recent = None,
                key::UP => recent.move_by(-1),
                key::DOWN => recent.move_by(1),
                key::PAGEUP => recent.move_by(-(cz_hub::recent::PAGE as isize)),
                key::PAGEDOWN => recent.move_by(cz_hub::recent::PAGE as isize),
                key::HOME => recent.move_by(isize::MIN),
                key::END => recent.move_by(isize::MAX),
                key::LEFT if press => recent.cycle(-1),
                key::RIGHT if press => recent.cycle(1),
                key::ENTER | key::KPENTER if press => {
                    self.wake_swallow = Some(code);
                    if let Some(value) = recent.value() {
                        let bytes = tx::paste_bytes(value, self.term.bracketed_paste);
                        self.pty.write(&bytes);
                    }
                    self.recent = None;
                }
                _ => {}
            }
            self.dirty = true;
            return true;
        }
        if self.picker.is_some() {
            self.picker_key(code, press);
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
        if matches!(code, key::T | key::G)
            && ((is_keypad && self.mods.fn_layer) || (self.mods.ctrl && self.mods.shift))
            && !self.sessions.is_empty()
            && self.deck.mode != Mode::Help
            && self.ov.is_none()
        {
            if press {
                self.wake_swallow = Some(code);
                if code == key::T {
                    self.new_session();
                } else {
                    self.open_picker();
                }
            }
            return true;
        }

        // Alt+Tab is czctl's: it opens the app switcher, which hides this terminal.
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
                let over = self.ov.is_some() || self.term.in_alt;
                self.deck.open_help(if over { HELP_OV } else { HELP_KEYS });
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
        if let Some(ov) = &mut self.ov {
            let bytes = input::key_bytes(
                code,
                &self.mods,
                ov.term.app_cursor,
                is_keypad,
                &self.sym,
                self.xkb.as_ref(),
            );
            match code {
                key::ESC if press => self.esc.set_tap(bytes),
                key::ESC => {}
                _ => ov.pty.write(&bytes),
            }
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

        // 3. Ctrl/Alt + F2, F5, F4, F7.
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
            self.repeat.follow(self.focus());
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
        match code {
            key::ESC if press => self.esc.set_tap(bytes),
            key::ESC => {}
            _ => self.pty.write(&bytes),
        }
        true
    }

    fn help_key(&mut self, code: u16, press: bool, mod_fn: bool, sk: Option<usize>) {
        use key::*;
        let soft = sk.filter(|_| press && !mod_fn).map(help_softkey);
        if (press && matches!(code, ESC | Q | BACKSPACE)) || soft == Some(HelpKey::Close) {
            self.deck.mode = self.deck.prev_mode;
            self.dirty = true;
            return;
        }
        if let Some(HelpKey::Tab(tab)) = soft {
            self.deck.help_tab = tab;
            self.dirty = true;
            return;
        }
        if soft == Some(HelpKey::ExportAll) {
            // With nothing to export, Help stays open.
            let prev = self.deck.prev_mode;
            let mode = std::mem::replace(&mut self.deck.mode, prev);
            if self.ov.is_none() && !self.open_overlay(true) {
                self.deck.mode = mode;
            }
            self.dirty = true;
            return;
        }
        // Left and Right change a toggle, so only Tab leaves that tab.
        let toggles = self.deck.help_tab == HELP_TOGGLES;
        if press && (code == TAB || (!toggles && matches!(code, LEFT | RIGHT))) {
            let step = if code == LEFT { HELP_TABS - 1 } else { 1 };
            self.deck.help_tab = (self.deck.help_tab + step) % HELP_TABS;
            self.dirty = true;
        } else if toggles {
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
        }
    }

    fn note_saved(&mut self, result: std::io::Result<String>) {
        let message = match result {
            Ok(name) => format!("Saved {name}"),
            Err(e) if e.to_string() == cz_hub::vault::LOCKED => cz_hub::vault::LOCKED.into(),
            Err(e) => format!("Save failed: {e}"),
        };
        self.save_notice = Some((sys::monotonic() + 1.5, message));
        self.dirty = true;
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
        } else if press && code == S {
            if self.saving.is_none() {
                match save::start(t, d) {
                    Ok(saving) => {
                        self.saving = Some(saving);
                        self.save_notice = Some((f64::INFINITY, "Saving...".into()));
                    }
                    Err(e) => self.note_saved(Err(e)),
                }
            }
        } else if press && (sk == Some(3) || ascii == b'w' || ascii == b'W') {
            d.unwrap = !d.unwrap;
            if !d.unwrap {
                d.pan_x = 0;
            }
        } else if press && (ascii == b'?' || ascii == b'/' || code == F1) {
            d.open_help(HELP_KEYS);
        } else if press && (ascii == b'v' || ascii == b'V') {
            self.prefs.font = self.prefs.font.next();
            self.save_and_resize();
            self.deck.clamp(&self.term, &self.prefs);
        } else if matches!(code, UP | K | F) {
            d.focused = None;
            d.scroll_by(t, p, 1);
        } else if matches!(code, DOWN | J | X) {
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

fn home_dir() -> Option<CString> {
    Some(prefs::user_home().map_or_else(|| cstr("/"), |h| cstr(h.as_os_str().as_bytes())))
}

fn shell_path() -> String {
    sys::login_shell()
}

fn session_spawn(name: &str, zmx: bool, create: bool, chdir: Option<CString>) -> Spawn {
    let sh = shell_path();
    let mut programs = Vec::new();
    let mut env = child_env();
    env.push((cstr("SHELL"), cstr(&sh)));
    if zmx {
        for argv in sessions::programs(name, create) {
            programs.push((cstr(&argv[0]), argv.iter().map(cstr).collect()));
        }
        // Holding Esc puts the terminal away, so Ctrl+\ stays with the program.
        env.push((cstr("ZMX_NO_DETACH_KEY"), cstr("1")));
    } else {
        if sys::valid_login_shell(&sh) {
            programs.push((cstr(&sh), vec![cstr(&sh), cstr("-l")]));
        }
        programs.push((cstr("/bin/bash"), vec![cstr("bash"), cstr("-l")]));
    }
    Spawn { programs, env, unset: child_unset(), chdir, stdin_fd: None }
}

fn open_live(g: &prefs::Geom, spawn: &Spawn) -> Option<Live> {
    let cell = (g.cw, g.ch);
    let pty = Pty::spawn(g.cols, g.rows, cell, spawn)?;
    let mut term = Term::new(g.cols, g.rows);
    term.cell = cell;
    let pty_dims = (g.cols, g.rows, cell);
    Some(Live { term, pty, pty_dims, colors_of: None, started: sys::monotonic() })
}

/// The sessions to start with, and which one to open: the one last on the screen, or a
/// new one. `keep_cwd` asks for a shell in this folder, so it always gets a new one.
fn first_sessions(zmx: bool, keep_cwd: bool) -> (Vec<Session>, usize, bool) {
    let infos = if zmx { sessions::list().unwrap_or_default() } else { Vec::new() };
    let first = sessions::pick_first(&infos, sessions::last().as_deref());
    let mut all: Vec<Session> =
        infos.into_iter().map(|i| Session::new(i.name, Some(i.shell), true)).collect();
    match first.filter(|_| !keep_cwd) {
        Some(at) => (all, at, false),
        None => {
            let name = sessions::free_name(all.iter().map(|s| s.name.as_str()));
            all.push(Session::new(name, None, zmx));
            let at = all.len() - 1;
            (all, at, true)
        }
    }
}

fn run(args: Args, prefs: Prefs, sys_theme: Theme) -> i32 {
    let g = prefs.live_geom(false);
    let chdir = if args.keep_cwd { None } else { home_dir() };
    let zmx = !explicit(&args) && sessions::available();
    let (mut shells, mut cur) = (Vec::new(), 0);
    let spawn = if explicit(&args) {
        let argv: Vec<CString> = args.cmd.iter().map(|a| cstr(a.as_bytes())).collect();
        let programs = vec![(argv[0].clone(), argv)];
        Spawn { programs, env: child_env(), unset: child_unset(), chdir, stdin_fd: None }
    } else {
        let create;
        (shells, cur, create) = first_sessions(zmx, args.keep_cwd);
        session_spawn(&shells[cur].name, zmx, create, chdir)
    };
    let Some(live) = open_live(&g, &spawn) else { return 1 };
    if let Some(s) = shells.get_mut(cur) {
        if zmx {
            sessions::save_last(&s.name);
        } else {
            s.shell = Some(live.pty.pid);
        }
    }

    let inputs = Inputs::open();
    let (shift, ctrl, alt) = input::sync_modifiers(&inputs.devs);
    let (battery, charging) = sys::battery();
    let session = (cur + 1, shells.len());
    let mut app = App {
        term: live.term,
        colors_of: live.colors_of,
        pty_dims: live.pty_dims,
        fg_checked: 0.0,
        prefs,
        deck: Deck { battery, charging, session, clock: sys::clock(), ..Deck::default() },
        sys_theme,
        pty: live.pty,
        ov: None,
        recent: None,
        recent_qr: None,
        save_notice: None,
        saving: None,
        session_log: save::SessionLogger::new(),
        inputs,
        sym: input::keypad_sym_map(),
        xkb: Xkb::load(),
        sessions: shells,
        cur,
        prev: None,
        zmx,
        picker: None,
        started: live.started,
        mods: Mods { shift, ctrl, alt, fn_layer: false },
        esc: EscKey::default(),
        repeat: KeyRepeat::default(),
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
    let mut last_row_check = sys::monotonic();

    'main: while RUNNING.load(Ordering::SeqCst) {
        if CHILD_EXITED.swap(false, Ordering::SeqCst) {
            for pid in sys::reap() {
                if app.ov.as_ref().is_some_and(|o| o.pty.pid == pid) {
                    app.close_overlay();
                } else if !app.client_gone(pid) {
                    break 'main;
                }
            }
        }
        if HIDE.swap(false, Ordering::SeqCst) {
            app.hidden = true;
            app.recent = None;
            app.recent_qr = None;
            app.picker = None;
            app.esc.cancel();
            app.repeat.stop();
        }
        if SHOW.swap(false, Ordering::SeqCst) {
            app.show_again();
        }
        if let Some(saving) = app.saving.take_if(|s| s.done()) {
            app.note_saved(saving.finish());
        }
        let now = sys::monotonic();
        if app.save_notice.as_ref().is_some_and(|(until, _)| now >= *until) {
            app.save_notice = None;
            app.dirty = true;
        }
        if now - last_theme_check >= 1.5 {
            last_theme_check = now;
            let before = app.theme();
            app.sys_theme = prefs::system_theme();
            if app.theme() != before {
                app.dirty = true;
            }
            let clock = sys::clock();
            if clock != app.deck.clock {
                app.deck.clock = clock;
                app.dirty |= app.prefs.chrome == ChromeMode::Bars;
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

        // What the sessions run changes while the picker is open.
        if app.picker.is_some() && now - last_row_check >= 1.0 {
            last_row_check = now;
            app.dirty = true;
        }

        if let Some((di, code)) = app.repeat.due(now, app.focus()) {
            app.handle_key(di, KeyEvent { code, value: 2 }, &mut None);
        }

        if app.dirty && !app.hidden {
            let th = app.theme();
            if let Some(picker) = &app.picker {
                let name = app.sessions.get(picker.sel).filter(|s| s.kept);
                let name = name.map_or("", |s| s.name.as_str());
                canvas.session_modal(picker, &app.session_rows(), name, app.cur, th);
            } else if let Some(qr) = &app.recent_qr {
                canvas.qr_modal(qr, th);
            } else if let Some(recent) = &app.recent {
                canvas.recent_modal(recent, th);
            } else if app.deck.mode == Mode::Help {
                canvas.help_modal(&app.prefs, &app.deck, th);
            } else if let Some(ov) = &app.ov {
                canvas.render_overlay(&ov.term, &app.prefs, th);
            } else {
                canvas.render_ui(&app.term, &app.prefs, &app.deck, th);
                if let Some((_, message)) = &app.save_notice {
                    canvas.save_footer(message, th);
                }
            }
            fb.blit(&canvas.buf);
            app.dirty = false;
        }

        let mut fds: Vec<_> = app.ptys().map(|pty| pty.poll_fd()).collect();
        let ov_idx = app.ov.is_some().then_some(1);
        let parked_base = 1 + usize::from(app.ov.is_some());
        let parked: Vec<_> = app.ptys().skip(parked_base).map(|pty| pty.pid).collect();
        let in_base = fds.len();
        fds.extend(app.inputs.poll_fds());
        let now = sys::monotonic();
        let wait = app.esc.wait_ms(now, app.repeat.wait_ms(now, 40));
        // SAFETY: fds is a valid array of pollfd for the duration of the call.
        let prc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait) };

        // Before anything below can close or swap a PTY.
        for (pty, fd) in app.ptys().zip(&fds) {
            if fd.revents != 0 {
                pty.flush();
            }
        }
        if app.esc.held(sys::monotonic()) {
            break;
        }
        if app.deck.browser {
            app.check_browser(false);
        }
        if prc <= 0 {
            continue;
        }

        // `POLLOUT` alone is neither: `flush` above was for that.
        let ready = |i: usize| fds[i].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
        let hangup = |i: usize| fds[i].revents & (libc::POLLHUP | libc::POLLERR) != 0;

        if ready(0) {
            let saved = app.term.rows_saved();
            let mut got = app.drain_main() == Some(true);
            app.deck.follow_output(&app.term, &app.prefs, saved);
            if app.term.alt_changed {
                app.term.alt_changed = false;
                if app.term.in_alt && app.deck.mode == Mode::Deck {
                    app.deck.mode = Mode::Live;
                    app.deck.scroll_off = 0;
                }
                app.sync_live_geom();
                got = true;
            }
            if got && app.ov.is_none() {
                app.dirty = true;
            }
            if hangup(0) && !got && !app.client_gone(app.pty.pid) {
                break;
            }
        }

        if let Some(i) = ov_idx.filter(|&i| ready(i)) {
            let mut buf = Vec::new();
            let got =
                app.ov.as_mut().and_then(|ov| ov.pty.read_all(&mut buf)).is_some_and(|n| n > 0);
            if let Some(ov) = &mut app.ov {
                ov.term.feed(&buf);
                ov.pty.reply(&mut ov.term.replies);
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

        for (n, &pid) in parked.iter().enumerate() {
            if ready(parked_base + n) && !app.drain_parked(pid) {
                app.client_gone(pid);
            }
        }

        let mut ext_on_desktop = None;
        let watch_at = in_base + app.inputs.devs.len();
        for di in 0..app.inputs.devs.len() {
            let keys = app.inputs.read(di, fds[in_base + di].revents);
            if app.hidden {
                continue;
            }
            for ev in keys {
                if app.track_held(di, ev) && !app.handle_key(di, ev, &mut ext_on_desktop) {
                    break;
                }
            }
        }
        for di in app.inputs.settle(fds.get(watch_at).map_or(0, |fd| fd.revents)) {
            app.device_gone(di);
        }
    }

    if let Some(ov) = app.ov.take() {
        ov.pty.signal(libc::SIGHUP, true);
        // SAFETY: waitpid on our own child, without blocking.
        unsafe { libc::waitpid(ov.pty.pid, std::ptr::null_mut(), libc::WNOHANG) };
    }
    // In `zmx`, this only ends the client: the session runs on.
    let parked = app.sessions.iter().filter_map(|s| s.parked.as_ref()).map(|l| &l.pty);
    for pty in std::iter::once(&app.pty).chain(parked) {
        pty.signal(libc::SIGHUP, false);
        // SAFETY: as above.
        unsafe { libc::waitpid(pty.pid, std::ptr::null_mut(), libc::WNOHANG) };
    }
    // A block still on its way to the card is worth the wait.
    if let Some(Err(e)) = app.saving.take().map(save::Saving::finish) {
        eprintln!("cz-term: save failed: {e}");
    }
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
    use deck::HELP_SOFTKEYS;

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
    fn help_opens_on_the_keys_and_closes_on_the_first_soft_key() {
        let mut d = Deck { mode: Mode::Deck, help_tab: HELP_TOGGLES, ..Deck::default() };
        d.open_help(HELP_KEYS);
        assert_eq!((d.mode, d.prev_mode, d.help_tab), (Mode::Help, Mode::Deck, HELP_KEYS));
        let keys: Vec<_> = (0..5).map(|slot| (HELP_SOFTKEYS[slot], help_softkey(slot))).collect();
        assert_eq!(
            keys,
            [
                ("Close", HelpKey::Close),
                ("TermKey", HelpKey::Tab(HELP_KEYS)),
                ("ov Keys", HelpKey::Tab(HELP_OV)),
                ("Toggles", HelpKey::Tab(HELP_TOGGLES)),
                ("->OV All", HelpKey::ExportAll),
            ]
        );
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
            c.render_ui(&t, &prefs, &d, Theme::KaliDark);
            assert_eq!(c.to_ppm().len(), 163215);
            demo_sessions(&mut c, &t, Theme::KaliDark);
            assert_eq!(c.to_ppm().len(), 163215);
        }
    }

    #[test]
    fn session_spawn_exports_resolved_shell_with_and_without_zmx() {
        let expected = cstr(shell_path());
        for zmx in [false, true] {
            let sp = session_spawn("term1", zmx, true, None);
            let sh_env = sp.env.iter().find(|(k, _)| k.as_bytes() == b"SHELL").map(|(_, v)| v);
            assert_eq!(sh_env, Some(&expected));
        }
    }
}
