//! Save just the marked command, never the pager's whole-history fallback.
use crate::deck::Deck;
use crate::term::{trimmed_len, CmdBlock, CmdState, Term, ATTR_INVIS, ATTR_SPACER};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::thread::{self, JoinHandle};

const MAX_SESSION_NAME_LEN: usize = 128;

/// Sample the shell while it waits at the prompt. Looking it up on save
/// would show the wrong directory after a later `cd`.
pub fn note_folder(t: &mut Term, shell: Option<libc::pid_t>) {
    if let (Some(pid), Some(b)) = (shell, t.cmds.back_mut()) {
        if b.state == CmdState::Prompt && b.cwd.is_none() {
            b.cwd = fs::read_link(format!("/proc/{pid}/cwd")).ok();
        }
    }
}

pub fn sanitize_session_name(raw: &str) -> Option<&str> {
    if raw.is_empty()
        || raw.len() > MAX_SESSION_NAME_LEN
        || raw.starts_with('.')
        || raw.contains("..")
        || raw.contains('/')
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let mut comps = Path::new(raw).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Some(raw),
        _ => None,
    }
}

pub fn is_vault_locked_io(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EPERM)
        || err.kind() == io::ErrorKind::PermissionDenied
        || err.to_string() == cz_hub::vault::LOCKED
}

fn map_vault_err(err: io::Error) -> io::Error {
    if is_vault_locked_io(&err) {
        io::Error::new(io::ErrorKind::PermissionDenied, cz_hub::vault::LOCKED)
    } else {
        err
    }
}

fn captures_root() -> Option<(PathBuf, bool)> {
    if let Some(dir) = std::env::var_os("CZ_CAPTURES_DIR").filter(|p| !p.is_empty()) {
        return Some((PathBuf::from(dir), false));
    }
    crate::prefs::user_home().map(|h| (h.join("captures"), true))
}

fn stamp() -> io::Result<String> {
    // SAFETY: the input and output of localtime_r are separate, live objects.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return Err(io::Error::last_os_error());
        }
        tm
    };
    Ok(format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    ))
}

/// The folder for saved blocks, and how to show it.
pub fn resolve_notes_dir_in(captures_root: &Path, hub_path: &Path) -> (PathBuf, String) {
    let active = cz_hub::Hub::at(hub_path)
        .read()
        .active_session
        .as_deref()
        .and_then(sanitize_session_name)
        .map(str::to_owned);
    match active {
        Some(session) => (
            captures_root.join("sessions").join(&session).join("artifacts/notes"),
            format!("~/captures/sessions/{session}/artifacts/notes"),
        ),
        None => (captures_root.join("notes"), "~/captures/notes".to_string()),
    }
}

/// Read the parsed screen cells, including wrapped rows longer than the pan
/// view's limit. No ANSI escapes, hidden text or double-width padding.
fn text(t: &Term, first: u64, last: u64, start: usize, end: Option<usize>) -> io::Result<String> {
    let mut out = String::new();
    for abs in first..=last {
        let row = abs
            .checked_sub(t.sb_base_abs)
            .and_then(|n| t.vrow(n as usize))
            .ok_or_else(|| io::Error::other("Block left scrollback"))?;
        let limit = if abs == last { end.unwrap_or(row.cells.len()) } else { row.cells.len() };
        let limit = limit.min(row.cells.len());
        let len = if row.wrapped { limit } else { trimmed_len(row.cells, limit) };
        let from = if abs == first { start.min(len) } else { 0 };
        for cell in &row.cells[from..len] {
            if cell.attr & ATTR_SPACER == 0 {
                let ch = char::from_u32(cell.ch).unwrap_or(char::REPLACEMENT_CHARACTER);
                out.push(if cell.attr & ATTR_INVIS != 0 || ch.is_control() { ' ' } else { ch });
            }
        }
        if !row.wrapped || abs == last {
            out.push('\n');
        }
    }
    Ok(out)
}

/// A block's text, taken from the screen before anything can scroll it away.
struct Log {
    /// The filename without its number and extension.
    stem: String,
    text: String,
}

fn capture(t: &Term, b: &CmdBlock, stamp: &str) -> io::Result<Log> {
    if !b.has_output || b.state != CmdState::Done {
        return Err(io::Error::other("Select a finished command"));
    }
    if b.input_abs >= b.output_abs {
        return Err(io::Error::other("Command text unavailable"));
    }
    let input = text(t, b.input_abs, b.output_abs - 1, b.input_col, None)?;
    let command = input.trim().replace('\n', "\\n");
    let slug: String = command
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .collect();
    let slug = if slug.is_empty() { "cmd" } else { &slug };
    let cwd = b.cwd.as_deref().map_or_else(
        || "unknown".to_string(),
        |path| path.to_string_lossy().replace(char::is_control, "?"),
    );
    let output = text(t, b.output_abs, b.end_abs, 0, b.end_col)?;
    Ok(Log {
        stem: format!("{stamp}-{slug}"),
        text: format!(
            "Saved: {stamp}\nCwd: {cwd}\nCommand: {command}\nExit: {}\n\n{output}",
            b.exit_code
        ),
    })
}

fn write(log: &Log, dir: &Path) -> io::Result<String> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(map_vault_err)?;
    let tmp = dir.join(format!(".{}.{}.tmp", log.stem, std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(map_vault_err)?;
    let result = file
        .write_all(log.text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| publish(&tmp, &log.stem, dir))
        .map_err(map_vault_err);
    let _ = fs::remove_file(&tmp);
    // The file is complete; this only makes its name survive a power cut too.
    let _ = File::open(dir).and_then(|dir| dir.sync_all());
    result
}

/// A link, unlike a rename, never replaces a file that is already there.
fn publish(tmp: &Path, stem: &str, dir: &Path) -> io::Result<String> {
    for count in 0..100 {
        let suffix = if count == 0 { String::new() } else { format!("-{count}") };
        let name = format!("{stem}{suffix}.log");
        match fs::hard_link(tmp, dir.join(&name)) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            other => return other.map(|()| name),
        }
    }
    Err(io::Error::other("Too many files with same name"))
}

/// A block on its way to the card, which can take seconds to flush.
pub struct Saving(JoinHandle<io::Result<String>>);

impl Saving {
    pub fn done(&self) -> bool {
        self.0.is_finished()
    }

    /// The filename. Waits for the write when it is not [`done`](Self::done).
    pub fn finish(self) -> io::Result<String> {
        self.0.join().unwrap_or_else(|_| Err(io::Error::other("Writer stopped")))
    }
}

/// Take the block's text now and write it on a thread.
pub fn start(t: &Term, deck: &Deck) -> io::Result<Saving> {
    let b = deck.focused_cmd(t).ok_or_else(|| io::Error::other("No command block"))?;
    let (captures, check_vault) =
        captures_root().ok_or_else(|| io::Error::other("No home directory"))?;
    let log = capture(t, b, &stamp()?)?;
    let hub = cz_hub::Hub::open();
    let worker = move || {
        if check_vault {
            cz_hub::vault::check().map_err(map_vault_err)?;
        }
        let (notes_dir, display_prefix) = resolve_notes_dir_in(&captures, hub.path());
        let name = write(&log, &notes_dir)?;
        // Only publish the generated path. Command arguments and output may
        // contain secrets, so they stay in the private file.
        let _ = hub.push(cz_hub::Target::new(
            cz_hub::Kind::Text,
            format!("{display_prefix}/{name}"),
            "cz-term",
            "Saved block",
        ));
        Ok(name)
    };
    thread::Builder::new().name("save-block".into()).spawn(worker).map(Saving)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_root(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("cz-term-save-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn save(t: &Term, b: &CmdBlock, home: &Path, stamp: &str) -> io::Result<String> {
        write(&capture(t, b, stamp)?, &home.join("captures/notes"))
    }

    #[test]
    fn saves_only_the_selected_block_and_never_overwrites() {
        let mut t = Term::new(10, 5);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        note_folder(&mut t, Some(std::process::id() as libc::pid_t));
        t.feed(b"/bin/echo hello world\r\n\x1b]133;C\x07");
        t.feed("\x1b[31m0123456789foo\x1b[0m\r\nabc中\r\n\x1b]133;D;2\x07".as_bytes());
        t.feed(
            b"\x1b]133;A\x07$ \x1b]133;B\x07true\r\n\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07$ secret",
        );
        let b = &t.cmds[0];
        let home = tmp_root("block");
        let name = save(&t, b, &home, "20261220-091000").unwrap();
        assert_eq!(name, "20261220-091000-echo.log");
        assert_eq!(save(&t, b, &home, "20261220-091000").unwrap(), "20261220-091000-echo-1.log");
        let file = home.join("captures/notes").join(name);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            format!(
                "Saved: 20261220-091000\nCwd: {}\nCommand: /bin/echo hello world\nExit: 2\n\n0123456789foo\nabc中\n",
                std::env::current_dir().unwrap().display()
            )
        );
        let last = Deck::default().focused_cmd(&t).unwrap();
        let name = save(&t, last, &home, "20261220-091001").unwrap();
        assert!(fs::read_to_string(home.join("captures/notes").join(name))
            .unwrap()
            .ends_with("Command: true\nExit: 0\n\n\n"));
        let left = fs::read_dir(home.join("captures/notes")).unwrap().flatten();
        assert!(left.map(|f| f.file_name()).all(|f| f.to_string_lossy().ends_with(".log")));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn respects_the_last_output_column_even_without_a_newline() {
        for sample in ["short", "0123456789"] {
            let mut t = Term::new(10, 4);
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07");
            t.feed(sample.as_bytes());
            t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
            let b = &t.cmds[0];
            assert_eq!(
                text(&t, b.output_abs, b.end_abs, 0, b.end_col).unwrap(),
                format!("{sample}\n")
            );
        }
    }

    #[test]
    fn refuses_live_and_expired_blocks() {
        let mut t = Term::new(10, 5);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07");
        assert!(start(&t, &Deck::default()).is_err());
        t.feed(b"\x1b]133;D;0\x07");
        t.sb_base_abs = 10;
        assert!(start(&t, &Deck::default()).is_err());
    }

    #[test]
    fn a_link_that_cannot_be_made_leaves_nothing_behind() {
        let dir = tmp_root("full");
        let log = Log { stem: "s".into(), text: "new".into() };
        for count in 0..100 {
            let suffix = if count == 0 { String::new() } else { format!("-{count}") };
            fs::write(dir.join(format!("s{suffix}.log")), "old").unwrap();
        }
        assert!(write(&log, &dir).is_err());
        let files: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(files.len(), 100);
        assert!(files.iter().all(|f| fs::read_to_string(f.path()).unwrap() == "old"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn active_session_routes_saved_notes() {
        let root = tmp_root("route");
        let caps = root.join("captures");
        let hub_path = root.join("cz-targets.json");

        let (dir_inactive, prefix_inactive) = resolve_notes_dir_in(&caps, &hub_path);
        assert_eq!(dir_inactive, caps.join("notes"));
        assert_eq!(prefix_inactive, "~/captures/notes");

        fs::write(&hub_path, r#"{"active_session":"../escape"}"#).unwrap();
        assert_eq!(resolve_notes_dir_in(&caps, &hub_path).0, caps.join("notes"));

        cz_hub::Hub::at(&hub_path)
            .update(|f| f.active_session = Some("ops-20261222-1700".into()))
            .unwrap();
        let (dir_active, prefix_active) = resolve_notes_dir_in(&caps, &hub_path);
        assert_eq!(dir_active, caps.join("sessions/ops-20261222-1700/artifacts/notes"));
        assert_eq!(prefix_active, "~/captures/sessions/ops-20261222-1700/artifacts/notes");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn locked_vault_errors_say_so() {
        assert!(is_vault_locked_io(&io::Error::from_raw_os_error(libc::EPERM)));
        assert!(is_vault_locked_io(&io::Error::from(io::ErrorKind::PermissionDenied)));

        if unsafe { libc::geteuid() } != 0 {
            let root = tmp_root("locked");
            let caps = root.join("captures");
            fs::create_dir_all(&caps).unwrap();
            fs::set_permissions(&caps, fs::Permissions::from_mode(0o555)).unwrap();

            let log = Log { stem: "s".into(), text: "new".into() };
            let err = write(&log, &caps.join("notes")).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(err.to_string(), cz_hub::vault::LOCKED);

            fs::set_permissions(&caps, fs::Permissions::from_mode(0o755)).unwrap();
            fs::remove_dir_all(root).unwrap();
        }
    }
}
