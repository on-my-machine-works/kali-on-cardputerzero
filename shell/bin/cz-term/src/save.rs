//! Save just the marked command, never the pager's whole-history fallback, and log
//! finished commands to the active session.
use crate::deck::Deck;
use crate::term::{CmdBlock, CmdState, Term};
use std::ffi::CString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::RawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

pub const OUTPUT_PREVIEW_MAX_BYTES: usize = 512;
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

fn civil_from_unix(unix: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (unix / 86_400) as i64;
    let rem = unix % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, (rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32)
}

fn rfc3339_now() -> String {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil_from_unix(unix);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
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

pub fn strip_ansi(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1B {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' | b'P' | b'^' | b'_' | b'X' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1B && bytes.get(i + 1) == Some(&b'\\') {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => i += 1,
            }
            continue;
        }
        let rest = &raw[i..];
        let Some(ch) = rest.chars().next() else { break };
        i += ch.len_utf8();
        if !ch.is_control() || matches!(ch, '\n' | '\t') {
            out.push(ch);
        }
    }
    out
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn json_escape_into(dst: &mut String, s: &str) {
    dst.push('"');
    for ch in s.chars() {
        match ch {
            '"' => dst.push_str("\\\""),
            '\\' => dst.push_str("\\\\"),
            '\u{0008}' => dst.push_str("\\b"),
            '\u{000C}' => dst.push_str("\\f"),
            '\n' => dst.push_str("\\n"),
            '\r' => dst.push_str("\\r"),
            '\t' => dst.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(dst, "\\u{:04x}", c as u32);
            }
            c => dst.push(c),
        }
    }
    dst.push('"');
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedLogEntry {
    pub ts: String,
    pub cwd: String,
    pub cmd: String,
    pub exit_code: i32,
    pub duration_ms: Option<u64>,
    pub output_preview: String,
}

pub fn format_jsonl_line(entry: &CompletedLogEntry) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(192 + entry.cmd.len() + entry.output_preview.len());
    out.push_str("{\"ts\":");
    json_escape_into(&mut out, &entry.ts);
    out.push_str(",\"cwd\":");
    json_escape_into(&mut out, &entry.cwd);
    out.push_str(",\"cmd\":");
    json_escape_into(&mut out, &entry.cmd);
    let _ = write!(&mut out, ",\"exit_code\":{}", entry.exit_code);
    match entry.duration_ms {
        Some(ms) => {
            let _ = write!(&mut out, ",\"duration_ms\":{ms}");
        }
        None => out.push_str(",\"duration_ms\":null"),
    }
    out.push_str(",\"output_preview\":");
    let clean = strip_ansi(&entry.output_preview);
    let preview = truncate_utf8(&clean, OUTPUT_PREVIEW_MAX_BYTES);
    json_escape_into(&mut out, preview);
    out.push_str("}\n");
    out
}

pub fn append_command_jsonl_in(
    captures_root: &Path,
    session: &str,
    entry: &CompletedLogEntry,
    check_sys_vault: bool,
) -> io::Result<()> {
    let slug = sanitize_session_name(session)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid session name"))?;
    if check_sys_vault {
        cz_hub::vault::check().map_err(map_vault_err)?;
    }
    let session_dir = captures_root.join("sessions").join(slug);
    DirBuilder::new().recursive(true).mode(0o700).create(&session_dir).map_err(map_vault_err)?;
    let _ = fs::set_permissions(&session_dir, fs::Permissions::from_mode(0o700));
    let log_path = session_dir.join("commands.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&log_path)
        .map_err(map_vault_err)?;
    let _ = fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600));
    let line = format_jsonl_line(entry);
    file.write_all(line.as_bytes()).map_err(map_vault_err)
}

/// Reads the file again only after inotify reports a change in its folder.
pub struct SessionCache {
    hub_path: PathBuf,
    inotify_fd: RawFd,
    initialized: bool,
    stamp: Option<(Option<SystemTime>, u64, u64)>,
    cached: Option<String>,
}

impl SessionCache {
    pub fn open() -> Self {
        Self::at(cz_hub::default_path())
    }

    pub fn at(hub_path: PathBuf) -> Self {
        let mut inotify_fd = -1;
        if let Some(dir) = hub_path.parent() {
            if let Ok(cdir) = CString::new(dir.as_os_str().as_encoded_bytes()) {
                // SAFETY: non-blocking inotify descriptor closed in `Drop`.
                unsafe {
                    let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
                    if fd >= 0 {
                        let mask = libc::IN_MOVED_TO
                            | libc::IN_CLOSE_WRITE
                            | libc::IN_DELETE
                            | libc::IN_CREATE;
                        if libc::inotify_add_watch(fd, cdir.as_ptr(), mask) >= 0 {
                            inotify_fd = fd;
                        } else {
                            libc::close(fd);
                        }
                    }
                }
            }
        }
        Self { hub_path, inotify_fd, initialized: false, stamp: None, cached: None }
    }

    fn drain_inotify(&self) -> bool {
        if self.inotify_fd < 0 {
            return true;
        }
        let mut changed = false;
        let mut buf = [0u8; 1024];
        loop {
            // SAFETY: `buf` is valid writable memory of length `buf.len()`.
            let n = unsafe { libc::read(self.inotify_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                changed = true;
            } else {
                break;
            }
        }
        changed
    }

    pub fn active_session(&mut self) -> Option<&str> {
        if self.initialized && !self.drain_inotify() {
            return self.cached.as_deref();
        }
        let next_stamp =
            fs::metadata(&self.hub_path).ok().map(|m| (m.modified().ok(), m.len(), m.ino()));
        if !self.initialized || next_stamp != self.stamp {
            self.initialized = true;
            self.stamp = next_stamp;
            self.cached = if next_stamp.is_some() {
                cz_hub::Hub::at(&self.hub_path)
                    .read()
                    .active_session
                    .as_deref()
                    .and_then(sanitize_session_name)
                    .map(str::to_owned)
            } else {
                None
            };
        }
        self.cached.as_deref()
    }
}

impl Drop for SessionCache {
    fn drop(&mut self) {
        if self.inotify_fd >= 0 {
            // SAFETY: `inotify_fd` is owned exclusively by this struct.
            unsafe {
                libc::close(self.inotify_fd);
            }
        }
    }
}

type LogJob = (PathBuf, String, CompletedLogEntry, bool);

/// Writes on a thread of its own, so the terminal never waits for the SD card.
pub struct SessionLogger {
    cache: SessionCache,
    tx: Option<Sender<LogJob>>,
}

impl SessionLogger {
    pub fn new() -> Self {
        Self { cache: SessionCache::open(), tx: None }
    }

    fn ensure_worker(&mut self) -> Option<&Sender<LogJob>> {
        if self.tx.is_none() {
            let (tx, rx) = mpsc::channel::<LogJob>();
            if thread::Builder::new()
                .name("cmd-jsonl".into())
                .spawn(move || {
                    while let Ok((root, session, entry, check_vault)) = rx.recv() {
                        let _ = append_command_jsonl_in(&root, &session, &entry, check_vault);
                    }
                })
                .is_ok()
            {
                self.tx = Some(tx);
            }
        }
        self.tx.as_ref()
    }

    pub fn log_completed(&mut self, t: &mut Term) {
        if t.completed_cmds.is_empty() {
            return;
        }
        let completed = std::mem::take(&mut t.completed_cmds);
        let Some(session) = self.cache.active_session().map(str::to_owned) else {
            return;
        };
        let Some((root, check_vault)) = captures_root() else {
            return;
        };
        for id in completed {
            let Some(block) = t.cmd_by_id(id) else { continue };
            let Some(entry) = build_completed_entry(t, block) else { continue };
            if let Some(tx) = self.ensure_worker() {
                let _ = tx.send((root.clone(), session.clone(), entry, check_vault));
            }
        }
    }
}

pub fn build_completed_entry(t: &Term, b: &CmdBlock) -> Option<CompletedLogEntry> {
    if !b.has_output || b.state != CmdState::Done {
        return None;
    }
    let cmd = b
        .command_text
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            if b.input_abs < b.output_abs {
                t.extract_clean_span(b.input_abs, b.output_abs - 1, b.input_col, None, Some(4096))
                    .map(|s| s.trim().replace('\n', "\\n"))
            } else {
                None
            }
        })
        .unwrap_or_else(|| b.preview.clone());
    let cwd = b.cwd.as_deref().map_or_else(
        || "unknown".to_string(),
        |path| path.to_string_lossy().replace(char::is_control, "?"),
    );
    let raw_output = t
        .extract_clean_span(
            b.output_abs,
            b.end_abs,
            0,
            b.end_col,
            Some(OUTPUT_PREVIEW_MAX_BYTES * 2),
        )
        .unwrap_or_default();
    let clean = strip_ansi(&raw_output);
    let trimmed = clean.trim_end_matches('\n');
    let preview = truncate_utf8(trimmed, OUTPUT_PREVIEW_MAX_BYTES).to_string();
    Some(CompletedLogEntry {
        ts: rfc3339_now(),
        cwd,
        cmd,
        exit_code: b.exit_code,
        duration_ms: b.duration_ms,
        output_preview: preview,
    })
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
        let len = row.text_len(end.filter(|_| abs == last));
        let from = if abs == first { start.min(len) } else { 0 };
        for cell in &row.cells[from..len] {
            t.push_text(&mut out, cell);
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
    let command = if b.input_abs < b.output_abs {
        text(t, b.input_abs, b.output_abs - 1, b.input_col, None)?.trim().replace('\n', "\\n")
    } else {
        // `clear` erased the command line.
        let kept = b.command_text.clone().filter(|s| !s.is_empty());
        kept.ok_or_else(|| io::Error::other("Command text unavailable"))?
    };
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

    /// The column that was too small for a wide character is not part of the text, and a
    /// space that was printed in it is.
    #[test]
    fn saved_text_has_no_padding() {
        let mut t = Term::new(10, 8);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07echo a\r\n\x1b]133;C\x07");
        t.feed("012345678中e\u{301}\r\n012345678 中\r\n\x1b]133;D;0\x07".as_bytes());
        let log = capture(&t, &t.cmds[0], "now").unwrap();
        assert!(log.text.ends_with("\n\n012345678中e\u{301}\n012345678 中\n"), "{:?}", log.text);
        let (buf, _) = crate::deck::export_rows(&t, 1, 4).unwrap();
        let clean = strip_ansi(std::str::from_utf8(&buf).unwrap());
        assert_eq!(clean, "012345678中e\u{301}\n012345678 中\n");
    }

    /// `clear` erases the command line with the rest, but its output is there to save.
    #[test]
    fn saves_the_output_after_clear() {
        for clear in ["\x1b[H\x1b[2J\x1b[3J", "\x1b[3J\x1b[H\x1b[2J", "\x1b[H\x1b[J"] {
            let mut t = Term::new(20, 5);
            t.feed("old\r\n".repeat(9).as_bytes());
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07clear; seq 1 9\r\n\x1b]133;C\x07");
            t.feed(format!("{clear}1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n").as_bytes());
            t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
            let log = capture(&t, &t.cmds[0], "now").unwrap();
            assert_eq!(log.stem, "now-clear");
            let end = "Command: clear; seq 1 9\nExit: 0\n\n1\n2\n3\n4\n5\n6\n";
            assert!(log.text.ends_with(end), "{clear:?}: {:?}", log.text);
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
    fn osc133_completed_commands_append_jsonl_and_truncate_utf8_at_512_bytes() {
        let root = tmp_root("jsonl");
        let caps = root.join("captures");
        let mut t = Term::new(40, 12);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        note_folder(&mut t, Some(std::process::id() as libc::pid_t));
        t.feed(b"nmap -sV 10.0.0.1\r\n\x1b]133;C\x07");
        let mut big = String::from("\x1b[32m");
        big.push_str(&"a".repeat(510));
        big.push('中'); // 3 bytes -> straddles byte 512!
        big.push('🚀'); // 4 bytes
        big.push_str("\x1b[0m\r\n");
        t.feed(big.as_bytes());
        t.feed(b"\x1b]133;D;7\x07");

        assert_eq!(t.completed_cmds.len(), 1);
        let id = t.completed_cmds.pop().unwrap();
        let entry = build_completed_entry(&t, t.cmd_by_id(id).unwrap()).unwrap();
        assert_eq!(entry.cmd, "nmap -sV 10.0.0.1");
        assert_eq!(entry.exit_code, 7);
        assert!(entry.duration_ms.is_some());
        assert!(entry.output_preview.len() <= OUTPUT_PREVIEW_MAX_BYTES);
        assert!(entry.output_preview.starts_with(&"a".repeat(40)));
        assert!(!entry.output_preview.contains('\x1b'));

        let boundary = format!("{}中", "x".repeat(510));
        let cut = truncate_utf8(&boundary, OUTPUT_PREVIEW_MAX_BYTES);
        assert_eq!(cut.len(), 510);
        assert_eq!(strip_ansi("\x1b[1;31mhello\x1b[0m\x1b]0;title\x07!"), "hello!");

        append_command_jsonl_in(&caps, "ops-test", &entry, false).unwrap();
        let log_path = caps.join("sessions/ops-test/commands.jsonl");
        assert_eq!(fs::metadata(&log_path).unwrap().permissions().mode() & 0o777, 0o600);
        let raw = fs::read_to_string(&log_path).unwrap();
        assert_eq!(raw.lines().count(), 1);
        assert!(raw.contains("\"cmd\":\"nmap -sV 10.0.0.1\""));
        assert!(raw.contains("\"exit_code\":7"));
        assert!(!raw.contains("\\u001b"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inactive_session_skips_logging_and_active_session_routes_saved_notes() {
        let root = tmp_root("route");
        let caps = root.join("captures");
        let hub_path = root.join("cz-targets.json");
        let mut cache = SessionCache::at(hub_path.clone());

        assert_eq!(cache.active_session(), None);
        let (dir_inactive, prefix_inactive) = resolve_notes_dir_in(&caps, &hub_path);
        assert_eq!(dir_inactive, caps.join("notes"));
        assert_eq!(prefix_inactive, "~/captures/notes");

        fs::write(&hub_path, r#"{"active_session":"../escape"}"#).unwrap();
        assert_eq!(cache.active_session(), None);
        assert_eq!(resolve_notes_dir_in(&caps, &hub_path).0, caps.join("notes"));

        cz_hub::Hub::at(&hub_path)
            .update(|f| f.active_session = Some("ops-20261222-1700".into()))
            .unwrap();
        assert_eq!(cache.active_session(), Some("ops-20261222-1700"));
        let (dir_active, prefix_active) = resolve_notes_dir_in(&caps, &hub_path);
        assert_eq!(dir_active, caps.join("sessions/ops-20261222-1700/artifacts/notes"));
        assert_eq!(prefix_active, "~/captures/sessions/ops-20261222-1700/artifacts/notes");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn locked_vault_eperm_returns_vault_locked_error() {
        assert!(is_vault_locked_io(&io::Error::from_raw_os_error(libc::EPERM)));
        assert!(is_vault_locked_io(&io::Error::from(io::ErrorKind::PermissionDenied)));

        if unsafe { libc::geteuid() } != 0 {
            let root = tmp_root("locked");
            let caps = root.join("captures");
            fs::create_dir_all(&caps).unwrap();
            fs::set_permissions(&caps, fs::Permissions::from_mode(0o555)).unwrap();

            let entry = CompletedLogEntry {
                ts: "2026-12-22T08:00:00Z".into(),
                cwd: "/tmp".into(),
                cmd: "id".into(),
                exit_code: 0,
                duration_ms: Some(5),
                output_preview: "uid=1000".into(),
            };
            let err = append_command_jsonl_in(&caps, "ops-locked", &entry, false).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(err.to_string(), cz_hub::vault::LOCKED);

            fs::set_permissions(&caps, fs::Permissions::from_mode(0o755)).unwrap();
            fs::remove_dir_all(root).unwrap();
        }
    }
}
