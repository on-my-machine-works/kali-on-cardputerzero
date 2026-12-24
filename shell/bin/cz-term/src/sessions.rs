//! Shell sessions: several shells in one terminal, one on the screen at a time. Each
//! runs inside `zmx` (<https://github.com/neurosnap/zmx>), which keeps it alive when the
//! terminal closes and lets `zmx attach` open it over SSH. Without `zmx` the sessions
//! are plain shells that end with the terminal.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::sys::{self, Pty};
use crate::term::{CmdState, Term};
use crate::theme::Theme;
use unicode_width::UnicodeWidthStr;

/// How many sessions `Fn+T` opens. Sessions made elsewhere can add to these.
pub const MAX_SESSIONS: usize = 6;
pub const PICKER_ROWS: usize = 6;
/// Names are `term1`, `term2` and so on, so they are short to type over SSH.
const PREFIX: &str = "term";
const LIST_TIMEOUT: f64 = 0.8;

/// A session on a PTY of this terminal, with its screen and history.
pub struct Live {
    pub term: Term,
    pub pty: Pty,
    pub pty_dims: (usize, usize, (usize, usize)),
    pub colors_of: Option<Theme>,
    pub started: f64,
}

pub struct Session {
    pub name: String,
    /// The shell's pid. Inside `zmx` it is not the PTY's child.
    pub shell: Option<libc::pid_t>,
    /// Kept alive by `zmx`.
    pub kept: bool,
    /// The picker ended it, so its client leaving means the session is gone.
    pub ending: bool,
    /// Its PTY while another session is on the screen. `None` for the session on the
    /// screen, and for one that runs in `zmx` with no PTY here.
    pub parked: Option<Box<Live>>,
}

impl Session {
    pub fn new(name: String, shell: Option<libc::pid_t>, kept: bool) -> Session {
        Session { name, shell, kept, ending: false, parked: None }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Info {
    pub name: String,
    pub shell: libc::pid_t,
    pub clients: usize,
    pub created: u64,
}

fn zmx_bin() -> String {
    std::env::var("CZ_ZMX_BIN").ok().filter(|s| !s.is_empty()).unwrap_or("/usr/bin/zmx".into())
}

/// Whether new sessions can run in `zmx`. Not from inside a session: there
/// `zmx attach` would switch that session's terminal instead.
pub fn available() -> bool {
    std::env::var_os("ZMX_SESSION").is_none() && sys::executable(&zmx_bin())
}

/// The programs that open session `name`, to try in order. A new one starts in a
/// systemd scope of its own: in czctl's service, a czctl restart would end it.
pub fn programs(name: &str, create: bool) -> Vec<Vec<String>> {
    let attach = vec![zmx_bin(), "attach".into(), name.into()];
    if !create || !user_manager() {
        return vec![attach];
    }
    let scope = ["systemd-run", "--user", "--scope", "--quiet", "--collect", "--"];
    let scoped = scope.iter().map(|s| s.to_string()).chain(attach.iter().cloned()).collect();
    vec![scoped, attach]
}

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()).map(PathBuf::from)
}

fn user_manager() -> bool {
    runtime_dir().is_some_and(|d| d.join("systemd/private").exists())
}

/// The sessions `zmx` has, oldest first. `None` when it did not answer in time.
pub fn list() -> Option<Vec<Info>> {
    let mut child = Command::new(zmx_bin())
        .arg("list")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = sys::monotonic() + LIST_TIMEOUT;
    // The list is far smaller than the pipe, so `zmx` never waits for a reader.
    let done = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if sys::monotonic() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let mut text = String::new();
    child.stdout.take()?.read_to_string(&mut text).ok()?;
    done.then(|| parse_list(&text))
}

fn parse_list(text: &str) -> Vec<Info> {
    let mut out: Vec<Info> = text
        .lines()
        .filter_map(|line| {
            let get = |key: &str| {
                line.split('\t').find_map(|f| {
                    f.trim_start_matches(['→', ' ']).strip_prefix(key)?.strip_prefix('=')
                })
            };
            Some(Info {
                name: get("name")?.to_string(),
                // A session that did not answer has no pid.
                shell: get("pid")?.parse().ok()?,
                clients: get("clients")?.parse().ok()?,
                created: get("created").and_then(|c| c.parse().ok()).unwrap_or(0),
            })
        })
        .collect();
    out.sort_by(|a, b| (a.created, &a.name).cmp(&(b.created, &b.name)));
    out
}

pub fn kill(name: &str) {
    // The main loop reaps it with the other children.
    let _ = Command::new(zmx_bin())
        .args(["kill", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

pub fn is_ours(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|n| n.parse::<usize>().is_ok())
}

pub fn free_name<'a>(taken: impl Iterator<Item = &'a str> + Clone) -> String {
    (1..)
        .map(|n| format!("{PREFIX}{n}"))
        .find(|name| !taken.clone().any(|t| t == name))
        .unwrap_or_default()
}

fn last_path() -> Option<PathBuf> {
    runtime_dir().map(|d| d.join("cz-term.last"))
}

pub fn save_last(name: &str) {
    if let Some(p) = last_path() {
        let _ = std::fs::write(p, name);
    }
}

/// The session to open first: the last one on the screen, else the oldest of this
/// terminal's own that nobody else has open.
pub fn pick_first(infos: &[Info], last: Option<&str>) -> Option<usize> {
    last.and_then(|l| infos.iter().position(|i| i.name == l))
        .or_else(|| infos.iter().position(|i| is_ours(&i.name) && i.clients == 0))
}

pub fn last() -> Option<String> {
    std::fs::read_to_string(last_path()?).ok().map(|s| s.trim().to_string())
}

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub folder: String,
    pub what: String,
    pub state: State,
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Running,
    Exit(i32),
}

/// `term` is the session's screen when it has a PTY here: it knows the last command
/// line and how it ended. For the rest the running program's name has to do.
pub fn row(shell: Option<libc::pid_t>, term: Option<&Term>) -> Row {
    let folder = shell.map(folder_of).unwrap_or_default();
    let front = shell.and_then(sys::foreground_of).filter(|(pid, _)| Some(*pid) != shell);
    let cmd = term.and_then(|t| t.cmds.iter().rev().find(|b| b.state != CmdState::Prompt));
    if let Some((_, program)) = front {
        let line = cmd.filter(|b| b.state == CmdState::Running).map(|b| b.preview.clone());
        let what = line.filter(|l| !l.is_empty()).unwrap_or(program);
        return Row { folder, what, state: State::Running };
    }
    match cmd.filter(|b| b.state == CmdState::Done) {
        Some(b) => Row { folder, what: b.preview.clone(), state: State::Exit(b.exit_code) },
        None => Row { folder, what: String::new(), state: State::Idle },
    }
}

fn folder_of(pid: libc::pid_t) -> String {
    let Ok(dir) = std::fs::read_link(format!("/proc/{pid}/cwd")) else { return String::new() };
    if let Some(rest) = crate::prefs::user_home().and_then(|h| dir.strip_prefix(h).ok()) {
        let rest = rest.to_string_lossy();
        return if rest.is_empty() { "~".into() } else { format!("~/{rest}") };
    }
    dir.to_string_lossy().into_owned()
}

/// The end of a path, which tells folders apart, in at most `max` characters.
pub fn path_tail(path: &str, max: usize) -> String {
    if path.width() <= max {
        return path.to_string();
    }
    let fits = |&(at, _): &(usize, char)| path[at..].width() <= max.saturating_sub(2);
    let start = path.char_indices().rev().take_while(fits).last().map_or(path.len(), |(at, _)| at);
    format!("..{}", &path[start..])
}

pub struct Picker {
    pub sel: usize,
    /// Backspace was pressed on the selected row: the next one ends that session.
    pub confirm: bool,
}

impl Picker {
    pub fn move_by(&mut self, delta: isize, count: usize) {
        self.confirm = false;
        if count > 0 {
            self.sel = (self.sel as isize + delta).rem_euclid(count as isize) as usize;
        }
    }

    /// The first row shown.
    pub fn top(&self) -> usize {
        (self.sel + 1).saturating_sub(PICKER_ROWS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_zmx_list() {
        let text = "  name=work\tpid=40\tclients=1\tcreated=30\tcwd=file://cz/home/kali\n\
                    → name=term2\tpid=20\tclients=0\tcreated=20\n\
                    name=term1\tpid=10\tclients=0\tcreated=10\tcmd=a b\n\
                    \x20 name=stuck\terr=Timeout\tstatus=unreachable\n\nno sessions found in /x\n";
        let got = parse_list(text);
        let names: Vec<_> = got.iter().map(|i| (i.name.as_str(), i.shell, i.clients)).collect();
        assert_eq!(names, [("term1", 10, 0), ("term2", 20, 0), ("work", 40, 1)]);
    }

    #[test]
    fn the_first_session_is_the_last_one_used() {
        let info = |name: &str, clients| Info { name: name.into(), shell: 1, clients, created: 0 };
        let all = [info("work", 0), info("term1", 1), info("term2", 0)];
        assert_eq!(pick_first(&all, Some("work")), Some(0));
        assert_eq!(pick_first(&all, Some("gone")), Some(2));
        assert_eq!(pick_first(&all[..2], None), None);
    }

    #[test]
    fn names_fill_the_gaps() {
        assert_eq!(free_name([].into_iter()), "term1");
        assert_eq!(free_name(["term1", "work", "term3"].into_iter()), "term2");
        assert!(is_ours("term12") && !is_ours("terminal") && !is_ours("work"));
    }

    #[test]
    fn long_paths_keep_their_end() {
        assert_eq!(path_tail("~/a", 8), "~/a");
        assert_eq!(path_tail("~/loot/scans", 8), "../scans");
        assert_eq!(path_tail("~/loot/中文", 8), "..t/中文");
        assert_eq!(
            (path_tail("~/中文", 6), path_tail("~/中文", 5)),
            ("~/中文".into(), "..文".into())
        );
    }

    #[test]
    fn the_picker_wraps_and_scrolls() {
        let mut p = Picker { sel: 0, confirm: true };
        p.move_by(-1, 8);
        assert_eq!((p.sel, p.confirm, p.top()), (7, false, 2));
        p.move_by(1, 8);
        assert_eq!((p.sel, p.top()), (0, 0));
    }

    #[test]
    fn a_row_tells_how_the_last_command_ended() {
        let mut t = Term::new(53, 13);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07false\r\n\x1b]133;C\x07\x1b]133;D;1\x07");
        let r = row(None, Some(&t));
        assert_eq!((r.what.as_str(), r.state), ("false", State::Exit(1)));
        assert_eq!(row(None, None).state, State::Idle);
    }
}
