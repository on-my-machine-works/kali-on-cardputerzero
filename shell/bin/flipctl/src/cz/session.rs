//! Engagement sessions: one folder for the captures, notes and commands of a job, and
//! a `REPORT.md` of them.

use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SESSION_NAME_LEN: usize = 128;
const DEFAULT_RUNTIME_TARGETS: &str = "/run/user/1000/cz-targets.json";
const VAULT_LOCKED_BANNER: &str = "VAULT LOCKED";

static REPORT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum SessionError {
    InvalidName(String),
    VaultLocked,
    NotFound(String),
    Io(io::Error),
}

impl SessionError {
    #[cfg(test)]
    pub fn is_vault_locked(&self) -> bool {
        matches!(self, Self::VaultLocked)
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => write!(f, "invalid session name: {name:?}"),
            Self::VaultLocked => write!(f, "{VAULT_LOCKED_BANNER}: {}", cz_hub::vault::LOCKED),
            Self::NotFound(name) => write!(f, "session not found: {name}"),
            Self::Io(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for SessionError {}

pub fn is_vault_locked_io(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EPERM)
        || err.kind() == io::ErrorKind::PermissionDenied
        || err.to_string() == cz_hub::vault::LOCKED
}

fn map_vault_io(err: io::Error) -> SessionError {
    if is_vault_locked_io(&err) {
        SessionError::VaultLocked
    } else {
        SessionError::Io(err)
    }
}

/// The name becomes a directory name, so it must be one safe path component.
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

/// Empty is fine: the session then gets the default name.
#[cfg(feature = "slint")]
pub fn session_name_warning(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    if trimmed.is_empty() || sanitize_session_name(trimmed).is_some() {
        ""
    } else {
        "Avoid /, .., spaces, or leading dot."
    }
}

/// UTC `(year, month, day, hour, min, sec)`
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

fn rfc3339_utc(unix: u64) -> String {
    let (y, mo, d, h, mi, s) = civil_from_unix(unix);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `ops-YYYYMMDD-HHMM` in local time
pub fn default_session_slug() -> String {
    // SAFETY: `now` and `tm` are distinct, initialized stack variables.
    let local = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&now, &mut tm).is_null()).then_some(tm)
    };
    if let Some(tm) = local {
        format!(
            "ops-{:04}{:02}{:02}-{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min
        )
    } else {
        let (y, mo, d, h, mi, _) = civil_from_unix(now_unix());
        format!("ops-{y:04}{mo:02}{d:02}-{h:02}{mi:02}")
    }
}

pub fn default_hub_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CZ_HUB_PATH").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let default = cz_hub::default_path();
    if default.exists() || default.parent().is_some_and(Path::is_dir) {
        return default;
    }
    PathBuf::from(DEFAULT_RUNTIME_TARGETS)
}

/// The folder, and whether it is the one that `cz-vault` protects.
pub fn default_captures_root() -> (PathBuf, bool) {
    if let Some(dir) = std::env::var_os("CZ_CAPTURES_DIR").filter(|p| !p.is_empty()) {
        return (PathBuf::from(dir), false);
    }
    (flipper_ui::xdg::user_home().join("captures"), true)
}

fn check_vault_access(captures_root: &Path, check_sys_vault: bool) -> Result<(), SessionError> {
    if check_sys_vault {
        cz_hub::vault::check().map_err(map_vault_io)?;
    }
    if captures_root.exists() && unsafe { libc::geteuid() } != 0 {
        if let Ok(c_path) = std::ffi::CString::new(captures_root.as_os_str().as_encoded_bytes()) {
            // SAFETY: `c_path` is a valid NUL-terminated path string.
            let rc = unsafe { libc::access(c_path.as_ptr(), libc::W_OK) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                if is_vault_locked_io(&err) {
                    return Err(SessionError::VaultLocked);
                }
            }
        }
    }
    Ok(())
}

pub fn active_session_in(hub_path: &Path) -> Option<String> {
    cz_hub::Hub::at(hub_path)
        .read()
        .active_session
        .as_deref()
        .and_then(sanitize_session_name)
        .map(str::to_owned)
}

pub fn set_active_session_in(
    hub_path: &Path,
    session: Option<&str>,
) -> Result<cz_hub::HubFile, SessionError> {
    let validated = match session {
        Some(raw) => Some(
            sanitize_session_name(raw)
                .ok_or_else(|| SessionError::InvalidName(raw.to_string()))?
                .to_string(),
        ),
        None => None,
    };
    cz_hub::Hub::at(hub_path)
        .update(move |f| {
            f.active_session = validated;
        })
        .map_err(SessionError::Io)
}

fn create_dir_0700(path: &Path) -> Result<(), SessionError> {
    DirBuilder::new().recursive(true).mode(0o700).create(path).map_err(map_vault_io)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(map_vault_io)?;
    Ok(())
}

/// Start or resume a session. The folders come first, so that a locked vault leaves
/// no session active.
pub fn start_session_in(
    captures_root: &Path,
    hub_path: &Path,
    name: Option<&str>,
    check_sys_vault: bool,
) -> Result<String, SessionError> {
    let slug = match name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => sanitize_session_name(raw)
            .ok_or_else(|| SessionError::InvalidName(raw.to_string()))?
            .to_string(),
        None => default_session_slug(),
    };
    check_vault_access(captures_root, check_sys_vault)?;
    let sessions_root = captures_root.join("sessions");
    let session_dir = sessions_root.join(&slug);
    let artifacts_dir = session_dir.join("artifacts");
    let notes_dir = artifacts_dir.join("notes");
    create_dir_0700(&sessions_root)?;
    create_dir_0700(&session_dir)?;
    create_dir_0700(&artifacts_dir)?;
    create_dir_0700(&notes_dir)?;
    set_active_session_in(hub_path, Some(&slug))?;
    Ok(slug)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportSummary {
    pub session: String,
    pub report_path: PathBuf,
    pub command_count: usize,
    pub artifact_count: usize,
    pub artifact_bytes: u64,
}

#[derive(Debug)]
pub enum StopOutcome {
    AlreadyInactive,
    Stopped { session: String, report: Result<ReportSummary, SessionError> },
}

/// The session ends even if its report fails.
pub fn stop_session_in(
    captures_root: &Path,
    hub_path: &Path,
    check_sys_vault: bool,
) -> Result<StopOutcome, SessionError> {
    let prev = active_session_in(hub_path);
    set_active_session_in(hub_path, None)?;
    let Some(slug) = prev else {
        return Ok(StopOutcome::AlreadyInactive);
    };
    let report = generate_report_in(captures_root, &slug, check_sys_vault);
    Ok(StopOutcome::Stopped { session: slug, report })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionStatus {
    pub vault_locked: bool,
    pub active_session: Option<String>,
    pub command_count: usize,
    pub artifact_count: usize,
    pub artifact_bytes: u64,
    pub has_report: bool,
}

pub fn status_in(captures_root: &Path, hub_path: &Path, check_sys_vault: bool) -> SessionStatus {
    let vault_locked = check_vault_access(captures_root, check_sys_vault).is_err();
    let active_session = active_session_in(hub_path);
    if vault_locked {
        return SessionStatus {
            vault_locked: true,
            active_session,
            command_count: 0,
            artifact_count: 0,
            artifact_bytes: 0,
            has_report: false,
        };
    }
    let Some(ref slug) = active_session else {
        return SessionStatus {
            vault_locked: false,
            active_session: None,
            command_count: 0,
            artifact_count: 0,
            artifact_bytes: 0,
            has_report: false,
        };
    };
    let dir = captures_root.join("sessions").join(slug);
    let (command_count, artifact_count, artifact_bytes, has_report) = session_stats(&dir);
    SessionStatus {
        vault_locked: false,
        active_session,
        command_count,
        artifact_count,
        artifact_bytes,
        has_report,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEntry {
    pub name: String,
    pub active: bool,
    pub command_count: usize,
    pub artifact_count: usize,
    pub artifact_bytes: u64,
    pub has_report: bool,
    pub modified_unix: u64,
}

fn session_stats(session_dir: &Path) -> (usize, usize, u64, bool) {
    let cmd_count = fs::read_to_string(session_dir.join("commands.jsonl"))
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);
    let mut art_count = 0usize;
    let mut art_bytes = 0u64;
    let mut stack = vec![session_dir.join("artifacts")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name.as_bytes().starts_with(b".") {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                art_count += 1;
                art_bytes = art_bytes.saturating_add(meta.len());
            }
        }
    }
    let has_report = session_dir.join("REPORT.md").is_file();
    (cmd_count, art_count, art_bytes, has_report)
}

pub fn list_sessions_in(
    captures_root: &Path,
    hub_path: &Path,
    check_sys_vault: bool,
) -> Result<Vec<SessionEntry>, SessionError> {
    check_vault_access(captures_root, check_sys_vault)?;
    let active = active_session_in(hub_path);
    let sessions_dir = captures_root.join("sessions");
    let entries = match fs::read_dir(&sessions_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(map_vault_io(e)),
    };
    let mut list = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else { continue };
        if sanitize_session_name(&name).is_none() {
            continue;
        }
        let (command_count, artifact_count, artifact_bytes, has_report) = session_stats(&path);
        let modified_unix = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let is_active = active.as_deref() == Some(name.as_str());
        list.push(SessionEntry {
            name,
            active: is_active,
            command_count,
            artifact_count,
            artifact_bytes,
            has_report,
            modified_unix,
        });
    }
    list.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| b.modified_unix.cmp(&a.modified_unix))
            .then_with(|| b.name.cmp(&a.name))
    });
    Ok(list)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandRecord {
    pub ts: String,
    pub cwd: String,
    pub cmd: String,
    pub exit_code: i32,
    pub duration_ms: Option<u64>,
    pub output_preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactEntry {
    pub rel_path: String,
    pub size: u64,
    pub sha256: String,
    pub summary: String,
}

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const INIT: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self { state: Self::INIT, buf: [0u8; 64], buf_len: 0, total_len: 0 }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (&k, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(k).wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(add);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + need].copy_from_slice(&data[..need]);
            self.buf_len += need;
            data = &data[need..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);
        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }
}

#[cfg(test)]
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize_hex())
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { bytes: input.as_bytes(), pos: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, ch: u8) -> bool {
        self.skip_ws();
        if self.peek() == Some(ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        if self.pos + 4 > self.bytes.len() {
            return None;
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).ok()?;
        let val = u16::from_str_radix(s, 16).ok()?;
        self.pos += 4;
        Some(val)
    }

    fn parse_string(&mut self) -> Option<String> {
        self.skip_ws();
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let cp = 0x1_0000
                                        + (((u32::from(code) - 0xD800) << 10)
                                            | (u32::from(low) - 0xDC00));
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                } else {
                                    out.push(char::REPLACEMENT_CHARACTER);
                                }
                            } else {
                                out.push(char::REPLACEMENT_CHARACTER);
                            }
                        } else if let Some(ch) = char::from_u32(u32::from(code)) {
                            out.push(ch);
                        } else {
                            out.push(char::REPLACEMENT_CHARACTER);
                        }
                    }
                    _ => return None,
                }
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_i64(&mut self) -> Option<i64> {
        self.skip_ws();
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == digits_start {
            return None;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let int_part = raw.split(['.', 'e', 'E']).next()?;
        int_part.parse::<i64>().ok()
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match self.peek()? {
            b'"' => {
                self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.parse_string()?;
                    if !self.expect(b':') {
                        return None;
                    }
                    self.skip_value()?;
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_value()?;
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b't' if self.bytes.get(self.pos..self.pos + 4) == Some(b"true") => {
                self.pos += 4;
                Some(())
            }
            b'f' if self.bytes.get(self.pos..self.pos + 5) == Some(b"false") => {
                self.pos += 5;
                Some(())
            }
            b'n' if self.bytes.get(self.pos..self.pos + 4) == Some(b"null") => {
                self.pos += 4;
                Some(())
            }
            b'-' | b'0'..=b'9' => {
                self.parse_i64()?;
                Some(())
            }
            _ => None,
        }
    }
}

fn parse_command_line(line: &str) -> Option<CommandRecord> {
    let mut cur = JsonCursor::new(line);
    if !cur.expect(b'{') {
        return None;
    }
    let mut rec = CommandRecord::default();
    cur.skip_ws();
    if cur.peek() == Some(b'}') {
        return Some(rec);
    }
    loop {
        let key = cur.parse_string()?;
        if !cur.expect(b':') {
            return None;
        }
        cur.skip_ws();
        match key.as_str() {
            "ts" | "timestamp" => {
                if cur.peek() == Some(b'"') {
                    rec.ts = cur.parse_string()?;
                } else if let Some(n) = cur.parse_i64() {
                    rec.ts = rfc3339_utc(n.max(0) as u64);
                } else {
                    cur.skip_value()?;
                }
            }
            "cwd" => {
                if cur.peek() == Some(b'"') {
                    rec.cwd = cur.parse_string()?;
                } else {
                    cur.skip_value()?;
                }
            }
            "cmd" | "command" => {
                if cur.peek() == Some(b'"') {
                    rec.cmd = cur.parse_string()?;
                } else {
                    cur.skip_value()?;
                }
            }
            "exit_code" => {
                if let Some(n) = cur.parse_i64() {
                    rec.exit_code = n.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                } else {
                    cur.skip_value()?;
                }
            }
            "duration_ms" => {
                if cur.bytes.get(cur.pos..cur.pos + 4) == Some(b"null") {
                    cur.pos += 4;
                    rec.duration_ms = None;
                } else if let Some(n) = cur.parse_i64() {
                    rec.duration_ms = (n >= 0).then_some(n as u64);
                } else {
                    cur.skip_value()?;
                }
            }
            "output_preview" | "output" => {
                if cur.peek() == Some(b'"') {
                    rec.output_preview = cur.parse_string()?;
                } else {
                    cur.skip_value()?;
                }
            }
            _ => cur.skip_value()?,
        }
        cur.skip_ws();
        match cur.peek()? {
            b',' => cur.pos += 1,
            b'}' => return Some(rec),
            _ => return None,
        }
    }
}

/// Skips lines that are not valid, such as one cut off by a power loss.
pub fn parse_commands_jsonl(text: &str) -> Vec<CommandRecord> {
    text.lines().filter(|l| !l.trim().is_empty()).filter_map(parse_command_line).collect()
}

pub fn collect_artifacts(session_dir: &Path) -> Result<Vec<ArtifactEntry>, SessionError> {
    let artifacts_root = session_dir.join("artifacts");
    if !artifacts_root.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut stack = vec![artifacts_root];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(map_vault_io(e)),
        };
        for entry in entries {
            let entry = entry.map_err(map_vault_io)?;
            let name = entry.file_name();
            if name.as_bytes().starts_with(b".") {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(map_vault_io)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(session_dir)
                    .unwrap_or(&path)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                let sha256 = sha256_file(&path).map_err(map_vault_io)?;
                let summary = summarize_artifact_file(&rel, &path);
                out.push(ArtifactEntry { rel_path: rel, size: meta.len(), sha256, summary });
            }
        }
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
}

const MAX_SUMMARY_READ_BYTES: usize = 65_536;
const MFD_MINI_BYTES: usize = 20 * 16;
const DLT_LORATAP: u32 = 270;

fn summarize_artifact_file(rel_path: &str, path: &Path) -> String {
    let Some((prefix, truncated)) = read_artifact_prefix(path) else {
        return "-".into();
    };
    summarize_artifact_bytes(rel_path, &prefix, truncated).unwrap_or_else(|| "-".into())
}

fn read_artifact_prefix(path: &Path) -> Option<(Vec<u8>, bool)> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path).ok()?;
    let cap = MAX_SUMMARY_READ_BYTES + 1;
    let mut buf = Vec::new();
    file.take(cap as u64).read_to_end(&mut buf).ok()?;
    let truncated = buf.len() > MAX_SUMMARY_READ_BYTES;
    if truncated {
        buf.truncate(MAX_SUMMARY_READ_BYTES);
    }
    Some((buf, truncated))
}

pub fn summarize_artifact_bytes(rel_path: &str, prefix: &[u8], truncated: bool) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let lower_path = rel_path.to_ascii_lowercase();
    let file_name = lower_path.rsplit('/').next().unwrap_or(lower_path.as_str());
    let ext = file_name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let app_dir = lower_path
        .strip_prefix("artifacts/")
        .and_then(|rest| rest.split_once('/').map(|(dir, _)| dir))
        .unwrap_or("");

    match ext {
        "nfc" => summarize_nfc_text(prefix),
        "mfd" => summarize_mfd_bytes(prefix, truncated),
        "ndef" => summarize_ndef_file(prefix, truncated),
        "ook" => summarize_ook_text(prefix, truncated),
        "sub" => summarize_sub_text(prefix, truncated),
        "pcap" => summarize_loratap_pcap(prefix, truncated),
        "wiglecsv" => summarize_wigle_csv(prefix, truncated),
        "gpx" => summarize_gpx_xml(prefix, truncated),
        "jsonl" => match app_dir {
            "cz-loramon" => summarize_loramon_jsonl(prefix, truncated),
            "cz-mesh" => summarize_mesh_jsonl(prefix, truncated),
            "cz-radio" => summarize_radio_jsonl(prefix, truncated),
            _ if file_name.starts_with("loramon_") => summarize_loramon_jsonl(prefix, truncated),
            _ if file_name.starts_with("mesh_") => summarize_mesh_jsonl(prefix, truncated),
            _ if file_name.starts_with("ism_") => summarize_radio_jsonl(prefix, truncated),
            _ => summarize_loramon_jsonl(prefix, truncated)
                .or_else(|| summarize_mesh_jsonl(prefix, truncated))
                .or_else(|| summarize_radio_jsonl(prefix, truncated)),
        },
        "json" => match app_dir {
            "cz-subghz" => summarize_subghz_json(prefix),
            "cz-loramon" => summarize_loramon_json(prefix),
            "cz-radio" => summarize_radio_json(prefix),
            _ if file_name.starts_with("subghz_") => summarize_subghz_json(prefix),
            _ if file_name.starts_with("loramon_") => summarize_loramon_json(prefix),
            _ => summarize_subghz_json(prefix)
                .or_else(|| summarize_loramon_json(prefix))
                .or_else(|| summarize_radio_json(prefix)),
        },
        "csv" => {
            if app_dir == "cz-radio" || file_name.starts_with("sweep_") {
                summarize_radio_sweep_csv(prefix, truncated)
            } else {
                None
            }
        }
        "txt" => {
            if app_dir == "cz-bt" || file_name.starts_with("bt_devices_") {
                summarize_bt_txt(prefix, truncated)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn lossy_utf8_prefix(prefix: &[u8]) -> Option<&str> {
    match std::str::from_utf8(prefix) {
        Ok(s) => Some(s),
        Err(e) if e.valid_up_to() > 0 => std::str::from_utf8(&prefix[..e.valid_up_to()]).ok(),
        Err(_) => None,
    }
}

fn format_colon_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(3));
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02X}");
    }
    out
}

fn parse_spaced_hex(raw: &str) -> Vec<u8> {
    raw.split_whitespace().filter_map(|t| u8::from_str_radix(t, 16).ok()).collect()
}

fn summarize_ndef_records(raw: &[u8]) -> Option<(usize, &'static str)> {
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut primary: Option<&'static str> = None;

    while pos < raw.len() {
        let hdr = raw[pos];
        if hdr == 0x00 || hdr == 0xFE {
            break;
        }
        pos += 1;
        let me = hdr & 0x40 != 0;
        let sr = hdr & 0x10 != 0;
        let il = hdr & 0x08 != 0;
        let tnf = hdr & 0x07;

        let type_len = usize::from(*raw.get(pos)?);
        pos += 1;
        let payload_len = if sr {
            let l = usize::from(*raw.get(pos)?);
            pos += 1;
            l
        } else {
            let b = raw.get(pos..pos + 4)?;
            pos += 4;
            u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
        };
        let id_len = if il {
            let l = usize::from(*raw.get(pos)?);
            pos += 1;
            l
        } else {
            0
        };
        let needed = type_len.checked_add(id_len)?.checked_add(payload_len)?;
        if pos.checked_add(needed)? > raw.len() {
            break;
        }
        let type_bytes = &raw[pos..pos + type_len];
        pos += needed;

        if tnf != 0x00 {
            let kind = match tnf {
                0x01 if type_bytes == b"U" => "URI",
                0x01 if type_bytes == b"T" => "Text",
                0x01 if type_bytes == b"Sp" => "SmartPoster",
                0x02 if type_bytes.eq_ignore_ascii_case(b"application/vnd.wfa.wsc") => "Wi-Fi WSC",
                0x02 => "MIME",
                0x03 => "URI",
                0x04 => "External",
                _ => "Record",
            };
            if primary.is_none() {
                primary = Some(kind);
            }
            count += 1;
        }
        if me || count >= 64 {
            break;
        }
    }
    Some((count, primary?))
}

fn extract_tlv_03(stream: &[u8]) -> Option<&[u8]> {
    let mut i = 0usize;
    while i < stream.len() {
        match stream[i] {
            0x00 => i += 1,
            0xFE => break,
            tag => {
                i += 1;
                let first_len = *stream.get(i)?;
                i += 1;
                let len = if first_len == 0xFF {
                    let hi = usize::from(*stream.get(i)?);
                    let lo = usize::from(*stream.get(i + 1)?);
                    i += 2;
                    (hi << 8) | lo
                } else {
                    usize::from(first_len)
                };
                let end = i.saturating_add(len).min(stream.len());
                if tag == 0x03 {
                    return (end > i).then_some(&stream[i..end]);
                }
                i = end;
            }
        }
    }
    None
}

fn type2_posture(pages: &[(usize, [u8; 4])], pages_total: usize) -> Option<String> {
    let get_page =
        |idx: usize| -> Option<[u8; 4]> { pages.iter().find(|(n, _)| *n == idx).map(|(_, p)| *p) };
    let total = pages_total.max(pages.iter().map(|(n, _)| *n + 1).max().unwrap_or(0));
    if total < 16 {
        return None;
    }
    let static_locked = get_page(2).is_some_and(|p| p[2] != 0 || p[3] != 0);
    let has_ntag_cfg = matches!(total, 20 | 41 | 45 | 135 | 231);
    let dyn_locked = has_ntag_cfg
        && total >= 20
        && get_page(total - 5).is_some_and(|p| p[0] != 0 || p[1] != 0 || p[2] != 0);

    if has_ntag_cfg {
        if let (Some(cfg0), Some(cfg1)) = (get_page(total - 4), get_page(total - 3)) {
            let auth0 = usize::from(cfg0[3]);
            let prot = cfg1[0] & 0x80 != 0;
            if (cfg0 != [0, 0, 0, 0] || cfg1 != [0, 0, 0, 0]) && auth0 < total {
                return Some(if prot {
                    format!("R+W-Pwd p{auth0}")
                } else {
                    format!("Write-Pwd p{auth0}")
                });
            }
        }
    }
    if static_locked || dyn_locked {
        Some("Locked/RO".into())
    } else if pages.len() >= total {
        Some("Open".into())
    } else {
        None
    }
}

fn mfc_sector_range(sector: usize) -> (usize, usize) {
    if sector < 32 {
        (sector * 4, 4)
    } else {
        (128 + (sector - 32) * 16, 16)
    }
}

fn extract_mfc_mad_ndef(blocks: &[(usize, [u8; 16], bool)]) -> Option<(usize, &'static str)> {
    let max_blk = blocks.iter().map(|(idx, _, _)| *idx + 1).max()?;
    let sectors = if max_blk >= 256 {
        40
    } else if max_blk >= 64 {
        16
    } else {
        max_blk / 4
    };
    let mut payload = Vec::new();
    for sec in 1..sectors {
        if sec == 16 {
            continue;
        }
        let (first, count) = mfc_sector_range(sec);
        for blk_idx in first..first + count.saturating_sub(1) {
            if let Some((_, data, true)) = blocks.iter().find(|(i, _, _)| *i == blk_idx) {
                payload.extend_from_slice(data);
            }
        }
    }
    let ndef_raw = extract_tlv_03(&payload)?;
    summarize_ndef_records(ndef_raw)
}

fn summarize_nfc_text(prefix: &[u8]) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut has_header = false;
    let mut dev_type = String::new();
    let mut sub_type = String::new();
    let mut mfc_sub = String::new();
    let mut uid: Vec<u8> = Vec::new();
    let mut pages_total = 0usize;
    let mut pages_read_hdr: Option<usize> = None;
    let mut pages: Vec<(usize, [u8; 4])> = Vec::new();
    let mut blocks: Vec<(usize, [u8; 16], bool)> = Vec::new();
    let mut ndef_hex: Vec<u8> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("Filetype") && val.to_ascii_lowercase().contains("nfc device") {
            has_header = true;
        } else if key.eq_ignore_ascii_case("Device type") {
            dev_type = val.to_string();
        } else if key.eq_ignore_ascii_case("NTAG/Ultralight type") {
            sub_type = val.to_string();
        } else if key.eq_ignore_ascii_case("Mifare Classic type") {
            mfc_sub = val.to_string();
        } else if key.eq_ignore_ascii_case("UID")
            || key.eq_ignore_ascii_case("IDm")
            || key.eq_ignore_ascii_case("Manufacture id")
            || key.eq_ignore_ascii_case("PUPI")
        {
            if uid.is_empty() {
                uid = parse_spaced_hex(val);
            }
        } else if key.eq_ignore_ascii_case("Pages total") {
            pages_total = val.parse::<usize>().unwrap_or(0);
        } else if key.eq_ignore_ascii_case("Pages read") {
            pages_read_hdr = val.parse::<usize>().ok();
        } else if key.eq_ignore_ascii_case("NDEF") {
            ndef_hex = parse_spaced_hex(val);
        } else if let Some(num) = key.strip_prefix("Page ").or_else(|| key.strip_prefix("page ")) {
            if let Ok(idx) = num.trim().parse::<usize>() {
                let mut page = [0u8; 4];
                let mut count = 0usize;
                for tok in val.split_whitespace().take(4) {
                    page[count] =
                        if tok == "??" { 0 } else { u8::from_str_radix(tok, 16).unwrap_or(0) };
                    count += 1;
                }
                if count == 4 {
                    pages.push((idx, page));
                }
            }
        } else if let Some(num) = key.strip_prefix("Block ").or_else(|| key.strip_prefix("block "))
        {
            if let Ok(idx) = num.trim().parse::<usize>() {
                let mut blk = [0u8; 16];
                let mut known = false;
                let mut count = 0usize;
                for tok in val.split_whitespace().take(16) {
                    if tok != "??" {
                        if let Ok(b) = u8::from_str_radix(tok, 16) {
                            blk[count] = b;
                            known = true;
                        }
                    }
                    count += 1;
                }
                if count == 16 {
                    blocks.push((idx, blk, known));
                }
            }
        }
    }

    if !has_header {
        return None;
    }

    let label = if !sub_type.is_empty() {
        sub_type
    } else if !mfc_sub.is_empty() {
        format!("MIFARE Classic {mfc_sub}")
    } else if !dev_type.is_empty() {
        dev_type
    } else {
        "NFC Tag".into()
    };

    let mut parts = vec![label];
    if !uid.is_empty() {
        parts[0].push_str(&format!(" UID {}", format_colon_hex(&uid)));
    }

    if !blocks.is_empty() {
        let max_blk = blocks.iter().map(|(i, _, _)| *i + 1).max().unwrap_or(blocks.len());
        let sectors_total = if max_blk >= 256 {
            40
        } else if max_blk >= 64 {
            16
        } else {
            (max_blk / 4).max(1)
        };
        let mut sectors_read = 0usize;
        for sec in 0..sectors_total {
            let (first, cnt) = mfc_sector_range(sec);
            if blocks.iter().any(|(idx, _, known)| *known && *idx >= first && *idx < first + cnt) {
                sectors_read += 1;
            }
        }
        parts.push(format!("{sectors_read}/{sectors_total} sectors"));
        if let Some((cnt, kind)) = extract_mfc_mad_ndef(&blocks) {
            parts.push(format!("{cnt} NDEF ({kind})"));
        }
    } else if !pages.is_empty() {
        pages.sort_by_key(|(idx, _)| *idx);
        let read_cnt = pages_read_hdr.unwrap_or(pages.len());
        let total = pages_total.max(read_cnt);
        parts.push(format!("{read_cnt}/{total}p"));
        if let Some(posture) = type2_posture(&pages, total) {
            parts.push(posture);
        }
        let mut user = Vec::new();
        for (idx, p) in &pages {
            if *idx >= 4 {
                user.extend_from_slice(p);
            }
        }
        if let Some(ndef_bytes) = extract_tlv_03(&user) {
            if let Some((cnt, kind)) = summarize_ndef_records(ndef_bytes) {
                parts.push(format!("{cnt} NDEF ({kind})"));
            }
        }
    } else if !ndef_hex.is_empty() {
        if let Some((cnt, kind)) = summarize_ndef_records(&ndef_hex) {
            parts.push(format!("{cnt} NDEF ({kind})"));
        }
    }

    Some(parts.join(", "))
}

fn summarize_mfd_bytes(prefix: &[u8], truncated: bool) -> Option<String> {
    if truncated {
        return None;
    }
    let len = prefix.len();
    let classic = match len {
        MFD_MINI_BYTES => Some(("MIFARE Classic Mini", 5usize)),
        1024 => Some(("MIFARE Classic 1K", 16usize)),
        4096 => Some(("MIFARE Classic 4K", 40usize)),
        _ => None,
    };
    if let Some((name, sectors)) = classic {
        let uid = format_colon_hex(&prefix[..4]);
        let mut blocks = Vec::with_capacity(len / 16);
        for (idx, chunk) in prefix.chunks_exact(16).enumerate() {
            let mut b = [0u8; 16];
            b.copy_from_slice(chunk);
            blocks.push((idx, b, true));
        }
        let mut parts = vec![format!("{name} UID {uid}"), format!("{sectors}/{sectors} sectors")];
        if let Some((cnt, kind)) = extract_mfc_mad_ndef(&blocks) {
            parts.push(format!("{cnt} NDEF ({kind})"));
        }
        return Some(parts.join(", "));
    }

    if len < 64 || !len.is_multiple_of(4) || len > 1024 {
        return None;
    }
    let tag_kind = match len {
        64 => "Ultralight",
        80 => "Ultralight EV1 (20p)",
        164 => "Ultralight EV1 (41p)",
        180 => "NTAG213",
        504 | 540 => "NTAG215",
        924 => "NTAG216",
        _ => "Type 2 dump",
    };
    let uid = [prefix[0], prefix[1], prefix[2], prefix[4], prefix[5], prefix[6], prefix[7]];
    let total_pages = len / 4;
    let mut pages = Vec::with_capacity(total_pages);
    for (idx, chunk) in prefix.chunks_exact(4).enumerate() {
        pages.push((idx, [chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let mut parts =
        vec![format!("{tag_kind} UID {}", format_colon_hex(&uid)), format!("{total_pages}p")];
    if let Some(posture) = type2_posture(&pages, total_pages) {
        parts.push(posture);
    }
    if len > 16 {
        if let Some(ndef_bytes) = extract_tlv_03(&prefix[16..]) {
            if let Some((cnt, kind)) = summarize_ndef_records(ndef_bytes) {
                parts.push(format!("{cnt} NDEF ({kind})"));
            }
        }
    }
    Some(parts.join(", "))
}

fn summarize_ndef_file(prefix: &[u8], truncated: bool) -> Option<String> {
    let slice = extract_tlv_03(prefix).unwrap_or(prefix);
    let (cnt, kind) = summarize_ndef_records(slice)?;
    let plus = if truncated { "+" } else { "" };
    let noun = if cnt == 1 && !truncated { "record" } else { "records" };
    Some(format!("{cnt}{plus} NDEF {noun} ({kind})"))
}

fn estimate_short_te_us(mut widths: Vec<u32>) -> Option<u32> {
    widths.retain(|w| (50..=6_000).contains(w));
    if widths.is_empty() {
        return None;
    }
    widths.sort_unstable();
    let min_support = (widths.len() / 7).max(3);
    for &seed in &widths {
        let lo = (seed * 74) / 100;
        let hi = (seed * 130) / 100;
        let mut sum = 0u64;
        let mut cnt = 0usize;
        for &w in &widths {
            if w < lo {
                continue;
            }
            if w > hi {
                break;
            }
            sum += u64::from(w);
            cnt += 1;
        }
        if cnt >= min_support {
            return Some(((sum + (cnt as u64 / 2)) / cnt as u64) as u32);
        }
    }
    Some(widths[widths.len() / 4])
}

fn format_mhz(freq_hz: u64) -> String {
    format!("{:.2} MHz", freq_hz as f64 / 1_000_000.0)
}

fn summarize_ook_text(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut is_ook = false;
    let mut freq_hz: Option<u64> = None;
    let mut header_pulses: Option<usize> = None;
    let mut counted_pulses = 0usize;
    let mut widths = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix(';') {
            let meta = rest.trim();
            if meta.starts_with("pulse data") || meta.starts_with("ook ") {
                is_ook = true;
            }
            if let Some(v) = meta.strip_prefix("ook ") {
                header_pulses = v.split_whitespace().next().and_then(|n| n.parse::<usize>().ok());
            } else if let Some(v) =
                meta.strip_prefix("freq1 ").or_else(|| meta.strip_prefix("centerfreq "))
            {
                if freq_hz.is_none() {
                    freq_hz = v
                        .split_whitespace()
                        .next()
                        .and_then(|n| n.parse::<u64>().ok())
                        .filter(|&hz| hz > 0);
                }
            }
            continue;
        }
        let mut nums = line.split_whitespace().filter_map(|t| t.parse::<u32>().ok());
        if let (Some(mark), Some(gap)) = (nums.next(), nums.next()) {
            counted_pulses += 1;
            widths.push(mark);
            widths.push(gap);
        }
    }

    if !is_ook && counted_pulses == 0 {
        return None;
    }
    let pulses = header_pulses.unwrap_or(counted_pulses);
    let plus = if truncated && header_pulses.is_none() { "+" } else { "" };
    let mut parts = Vec::new();
    if let Some(hz) = freq_hz {
        parts.push(format!("{} OOK", format_mhz(hz)));
    } else {
        parts.push("OOK burst".into());
    }
    parts.push(format!("{pulses}{plus} pulses"));
    if let Some(te) = estimate_short_te_us(widths) {
        parts.push(format!("Te {te} us"));
    }
    Some(parts.join(", "))
}

fn summarize_sub_text(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut has_header = false;
    let mut freq_hz: Option<u64> = None;
    let mut protocol = String::new();
    let mut pulse_values = 0usize;
    let mut widths = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some((k, v)) = line.split_once(':') else { continue };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("Filetype") && val.to_ascii_lowercase().contains("subghz") {
            has_header = true;
        } else if key.eq_ignore_ascii_case("Frequency") {
            freq_hz = val.parse::<u64>().ok().filter(|&hz| hz > 0);
        } else if key.eq_ignore_ascii_case("Protocol") {
            protocol = val.to_string();
        } else if key.eq_ignore_ascii_case("RAW_Data") {
            for tok in val.split_whitespace() {
                if let Ok(signed) = tok.parse::<i64>() {
                    pulse_values += 1;
                    let w = signed.unsigned_abs().min(u64::from(u32::MAX)) as u32;
                    widths.push(w);
                }
            }
        }
    }

    if !has_header {
        return None;
    }
    let pairs = pulse_values / 2;
    let plus = if truncated { "+" } else { "" };
    let proto = if protocol.is_empty() { "RAW" } else { protocol.as_str() };
    let mut parts = Vec::new();
    if let Some(hz) = freq_hz {
        parts.push(format!("{} {proto}", format_mhz(hz)));
    } else {
        parts.push(format!("Sub-GHz {proto}"));
    }
    if pairs > 0 {
        parts.push(format!("{pairs}{plus} pulses"));
    }
    if let Some(te) = estimate_short_te_us(widths) {
        parts.push(format!("Te {te} us"));
    }
    Some(parts.join(", "))
}

fn summarize_subghz_json(prefix: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(prefix).ok()?;
    let obj = val.as_object()?;

    if let Some(pkts) = obj.get("packets").and_then(|v| v.as_array()) {
        let freq = obj
            .get("peak_freq_hz")
            .and_then(|v| v.as_u64())
            .filter(|&hz| hz > 0)
            .map(format_mhz)
            .or_else(|| obj.get("band").and_then(|v| v.as_str()).map(str::to_string))
            .unwrap_or_else(|| "Sub-GHz".into());
        let preset = obj.get("preset").and_then(|v| v.as_str()).unwrap_or("FSK");
        return Some(format!("{freq} ({preset}), {} packets", pkts.len()));
    }

    if let Some(bursts) = obj.get("bursts").and_then(|v| v.as_array()) {
        return Some(format!("{} OOK bursts", bursts.len()));
    }

    if obj.contains_key("profile") || obj.contains_key("pulses") {
        let freq = obj
            .get("freq_hz")
            .and_then(|v| v.as_u64())
            .map(format_mhz)
            .unwrap_or_else(|| "Sub-GHz".into());
        if let Some(model) = obj.get("rtl433").and_then(|r| r.get("model")).and_then(|m| m.as_str())
        {
            return Some(format!("{freq} OOK, {model}"));
        }
        let prof = obj.get("profile").and_then(|p| p.as_object());
        let pulses = prof.and_then(|p| p.get("pulse_count")).and_then(|v| v.as_u64()).unwrap_or(0);
        let te = prof.and_then(|p| p.get("te_us")).and_then(|v| v.as_u64()).unwrap_or(0);
        return Some(format!("{freq} OOK, {pulses} pulses, Te {te} us"));
    }

    if obj.contains_key("hex") && obj.contains_key("preset") {
        let band = obj.get("band").and_then(|v| v.as_str()).unwrap_or("Sub-GHz");
        let preset = obj.get("preset").and_then(|v| v.as_str()).unwrap_or("FSK");
        let rssi = obj.get("rssi_dbm").and_then(|v| v.as_i64()).unwrap_or(0);
        return Some(format!("{band} ({preset}), 1 packet ({rssi} dBm)"));
    }

    None
}

#[derive(Default)]
struct LoraMix {
    frames: usize,
    lorawan: usize,
    meshtastic: usize,
    meshcore: usize,
    raw: usize,
    senders: std::collections::BTreeSet<String>,
}

impl LoraMix {
    fn format(&self, truncated: bool) -> Option<String> {
        if self.frames == 0 {
            return None;
        }
        let plus = if truncated { "+" } else { "" };
        let noun = if self.frames == 1 && !truncated { "frame" } else { "frames" };
        let mut mix = Vec::new();
        if self.lorawan > 0 {
            mix.push(format!("{} LoRaWAN", self.lorawan));
        }
        if self.meshtastic > 0 {
            mix.push(format!("{} Meshtastic", self.meshtastic));
        }
        if self.meshcore > 0 {
            mix.push(format!("{} MeshCore", self.meshcore));
        }
        if self.raw > 0 {
            mix.push(format!("{} Raw", self.raw));
        }
        let senders = self.senders.len();
        let sender_part = if senders == 0 {
            String::new()
        } else if senders == 1 {
            ", 1 sender".into()
        } else {
            format!(", {senders} senders")
        };
        if mix.is_empty() {
            Some(format!("{}{plus} {noun}{sender_part}", self.frames))
        } else {
            Some(format!("{}{plus} {noun} ({}{sender_part})", self.frames, mix.join(", ")))
        }
    }
}

fn summarize_loratap_pcap(prefix: &[u8], truncated: bool) -> Option<String> {
    if prefix.len() < 24 {
        return None;
    }
    let magic_le = u32::from_le_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]);
    let is_le = match magic_le {
        0xa1b2_c3d4 | 0xa1b2_3c4d => true,
        0xd4c3_b2a1 | 0x4d3c_b2a1 => false,
        _ => return None,
    };
    let rd_u32 = |b: &[u8]| -> u32 {
        if is_le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    };
    if rd_u32(&prefix[20..24]) != DLT_LORATAP {
        return None;
    }

    let mut mix = LoraMix::default();
    let mut pos = 24usize;
    let mut partial_tail = truncated;
    while pos + 16 <= prefix.len() {
        let incl_len = rd_u32(&prefix[pos + 8..pos + 12]) as usize;
        pos += 16;
        if pos.checked_add(incl_len).is_none_or(|end| end > prefix.len()) {
            partial_tail = true;
            break;
        }
        let pkt = &prefix[pos..pos + incl_len];
        pos += incl_len;
        if pkt.len() < 15 {
            continue;
        }
        let lt_len = usize::from(u16::from_be_bytes([pkt[2], pkt[3]]));
        if lt_len < 15 || lt_len > pkt.len() {
            continue;
        }
        let sync_word = pkt[14];
        let phy = &pkt[lt_len..];
        mix.frames += 1;
        match sync_word {
            0x34 => {
                mix.lorawan += 1;
                if let Some(&mhdr) = phy.first() {
                    let mtype = (mhdr >> 5) & 0x07;
                    if (2..=5).contains(&mtype) && phy.len() >= 5 {
                        let addr = u32::from_le_bytes([phy[1], phy[2], phy[3], phy[4]]);
                        mix.senders.insert(format!("{addr:08X}"));
                    } else if mtype == 0 && phy.len() >= 17 {
                        let mut eui = [0u8; 8];
                        eui.copy_from_slice(&phy[9..17]);
                        eui.reverse();
                        mix.senders.insert(format_colon_hex(&eui));
                    }
                }
            }
            0x2B => {
                mix.meshtastic += 1;
                if phy.len() >= 8 {
                    let from = u32::from_le_bytes([phy[4], phy[5], phy[6], phy[7]]);
                    mix.senders.insert(format!("!{from:08x}"));
                }
            }
            0x12 => {
                mix.meshcore += 1;
                if phy.len() >= 2 {
                    mix.senders.insert(format!("mc:{:02x}", phy[1]));
                }
            }
            _ => mix.raw += 1,
        }
    }
    mix.format(partial_tail)
}

fn ingest_loramon_frame_obj(
    obj: &serde_json::Map<String, serde_json::Value>,
    mix: &mut LoraMix,
) -> bool {
    let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    let sync = obj.get("sync_word").and_then(|v| {
        v.as_u64().or_else(|| {
            v.as_str().and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
        })
    });
    if kind.is_empty() && sync.is_none() && !obj.contains_key("payload_hex") {
        return false;
    }
    mix.frames += 1;
    match (sync, kind) {
        (Some(0x34), _)
        | (_, "JOIN-REQ" | "JOIN-ACC" | "U-UP" | "U-DN" | "C-UP" | "C-DN" | "LoRaWAN") => {
            mix.lorawan += 1;
        }
        (Some(0x2B), _) | (_, "MESH" | "Meshtastic") => mix.meshtastic += 1,
        (Some(0x12), _) | (_, "MCORE" | "MeshCore") => mix.meshcore += 1,
        _ => mix.raw += 1,
    }
    let mut found_sender = false;
    if let Some(sender) = obj.get("sender").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        mix.senders.insert(sender.to_string());
        found_sender = true;
    } else if let Some(fields) = obj.get("fields").and_then(|v| v.as_object()) {
        for key in ["DevAddr", "DevEUI", "From", "Src", "Source"] {
            if let Some(val) = fields.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                mix.senders.insert(val.to_string());
                found_sender = true;
                break;
            }
        }
    }
    if !found_sender {
        if let Some(summary) = obj.get("summary").and_then(|v| v.as_str()) {
            for tok in summary.split_whitespace() {
                if let Some(v) = tok
                    .strip_prefix("DevAddr=")
                    .or_else(|| tok.strip_prefix("DevEUI="))
                    .or_else(|| tok.strip_prefix("From="))
                {
                    let clean = v.trim_matches(|c: char| c == ',' || c == ';');
                    if !clean.is_empty() {
                        mix.senders.insert(clean.to_string());
                        found_sender = true;
                    }
                }
            }
        }
    }
    if !found_sender && (sync == Some(0x12) || kind == "MCORE") {
        if let Some(hex) = obj.get("payload_hex").and_then(|v| v.as_str()) {
            if hex.len() >= 4 {
                mix.senders.insert(format!("mc:{}", &hex[2..4].to_ascii_lowercase()));
            }
        }
    }
    true
}

fn complete_lines(text: &str, truncated: bool) -> impl Iterator<Item = &str> {
    let slice = if truncated {
        match text.rfind('\n') {
            Some(idx) => &text[..idx],
            None => text,
        }
    } else {
        text
    };
    slice.lines().map(str::trim).filter(|l| !l.is_empty())
}

fn summarize_loramon_jsonl(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut mix = LoraMix::default();
    for line in complete_lines(text, truncated) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if let Some(obj) = val.as_object() {
            ingest_loramon_frame_obj(obj, &mut mix);
        }
    }
    mix.format(truncated)
}

fn summarize_loramon_json(prefix: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(prefix).ok()?;
    let mut mix = LoraMix::default();
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(obj) = item.as_object() {
                ingest_loramon_frame_obj(obj, &mut mix);
            }
        }
    } else if let Some(obj) = val.as_object() {
        if let Some(arr) = obj.get("frames").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(f) = item.as_object() {
                    ingest_loramon_frame_obj(f, &mut mix);
                }
            }
        } else {
            ingest_loramon_frame_obj(obj, &mut mix);
        }
    }
    mix.format(false)
}

fn summarize_mesh_jsonl(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut region = String::new();
    let mut meta_nodes: Option<u64> = None;
    let mut meta_chat: Option<u64> = None;
    let mut counted_nodes = 0u64;
    let mut counted_chat = 0u64;
    let mut recognized = false;

    for line in complete_lines(text, truncated) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(obj) = val.as_object() else { continue };
        match obj.get("type").and_then(|v| v.as_str()) {
            Some("meta") => {
                recognized = true;
                if let Some(r) = obj.get("region").and_then(|v| v.as_str()) {
                    region = r.to_string();
                }
                meta_nodes = obj.get("nodes_count").and_then(|v| v.as_u64());
                meta_chat = obj.get("chat_count").and_then(|v| v.as_u64());
            }
            Some("node") => {
                recognized = true;
                counted_nodes += 1;
            }
            Some("chat") => {
                recognized = true;
                counted_chat += 1;
            }
            _ => {}
        }
    }
    if !recognized {
        return None;
    }
    let nodes = meta_nodes.unwrap_or(counted_nodes);
    let chat = meta_chat.unwrap_or(counted_chat);
    let plus = if truncated && meta_nodes.is_none() { "+" } else { "" };
    let mut parts = Vec::new();
    if !region.is_empty() {
        parts.push(format!("Region {region}"));
    }
    parts.push(format!("{nodes}{plus} nodes"));
    parts.push(format!("{chat}{plus} chat messages"));
    Some(parts.join(", "))
}

fn summarize_radio_jsonl(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut events = 0usize;
    let mut devices = std::collections::BTreeSet::new();
    let mut first_model = String::new();

    for line in complete_lines(text, truncated) {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(obj) = val.as_object() else { continue };
        let Some(model) = obj.get("model").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
        else {
            continue;
        };
        events += 1;
        if first_model.is_empty() {
            first_model = model.to_string();
        }
        let id = obj
            .get("id")
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        devices.insert(format!("{model}#{id}"));
    }
    if events == 0 {
        return None;
    }
    let plus = if truncated { "+" } else { "" };
    let ev_noun = if events == 1 && !truncated { "ISM event" } else { "ISM events" };
    let dev_cnt = devices.len();
    Some(format!("{events}{plus} {ev_noun}, {dev_cnt}{plus} devices ({first_model})"))
}

fn summarize_radio_json(prefix: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(prefix).ok()?;
    let obj = val.as_object()?;
    let model = obj.get("model").and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
    Some(format!("1 ISM event ({model})"))
}

fn summarize_radio_sweep_csv(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut bins = 0usize;
    let mut min_hz = u64::MAX;
    let mut max_hz = 0u64;
    let mut peak_db = f64::NEG_INFINITY;

    for line in complete_lines(text, truncated) {
        if line.starts_with("bar,") || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() == 3 || cols.len() == 4 {
            let db_col = if cols.len() == 4 { cols[3] } else { cols[2] };
            if let (Ok(_bar), Ok(hz), Ok(db)) =
                (cols[0].parse::<u32>(), cols[1].parse::<f64>(), db_col.parse::<f64>())
            {
                if hz.is_finite() && hz > 0.0 {
                    bins += 1;
                    min_hz = min_hz.min(hz.round() as u64);
                    max_hz = max_hz.max(hz.round() as u64);
                    if db.is_finite() && db > peak_db {
                        peak_db = db;
                    }
                }
            }
        } else if cols.len() >= 7 {
            if let (Ok(hz_lo), Ok(hz_hi)) = (cols[2].parse::<f64>(), cols[3].parse::<f64>()) {
                if hz_lo.is_finite() && hz_hi.is_finite() && hz_lo > 0.0 && hz_hi >= hz_lo {
                    min_hz = min_hz.min(hz_lo.round() as u64);
                    max_hz = max_hz.max(hz_hi.round() as u64);
                    for raw_db in &cols[6..] {
                        if let Ok(db) = raw_db.parse::<f64>() {
                            if db.is_finite() {
                                bins += 1;
                                if db > peak_db {
                                    peak_db = db;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if bins == 0 {
        return None;
    }
    let plus = if truncated { "+" } else { "" };
    if min_hz <= max_hz && peak_db.is_finite() {
        Some(format!(
            "{bins}{plus} sweep bins ({:.2} to {:.2} MHz, peak {peak_db:.1} dB)",
            min_hz as f64 / 1_000_000.0,
            max_hz as f64 / 1_000_000.0
        ))
    } else {
        Some(format!("{bins}{plus} sweep bins"))
    }
}

fn summarize_wigle_csv(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut lines = complete_lines(text, truncated);
    let first = lines.next()?;
    if !first.starts_with("WigleWifi-") {
        return None;
    }
    let mut wifi = 0usize;
    let mut ble = 0usize;
    for line in lines {
        if line.starts_with("MAC,SSID,") {
            continue;
        }
        let kind = line.rsplit(',').next().unwrap_or("").trim();
        if kind.eq_ignore_ascii_case("WIFI") {
            wifi += 1;
        } else if kind.eq_ignore_ascii_case("BLE") || kind.eq_ignore_ascii_case("BT") {
            ble += 1;
        }
    }
    let plus = if truncated { "+" } else { "" };
    Some(format!("{wifi}{plus} Wi-Fi APs, {ble}{plus} BLE devices"))
}

fn count_xml_tag(haystack: &str, tag: &str) -> usize {
    let mut count = 0usize;
    let mut rest = haystack;
    while let Some(pos) = rest.find(tag) {
        let after = &rest[pos + tag.len()..];
        if after.starts_with([' ', '>', '/', '\t', '\r', '\n']) {
            count += 1;
        }
        rest = after;
    }
    count
}

fn summarize_gpx_xml(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    if !text.contains("<gpx") {
        return None;
    }
    let wpts = count_xml_tag(text, "<wpt");
    let trkpts = count_xml_tag(text, "<trkpt");
    let plus = if truncated { "+" } else { "" };
    if wpts > 0 && trkpts > 0 {
        Some(format!("{wpts}{plus} waypoints, {trkpts}{plus} trackpoints"))
    } else if wpts > 0 {
        Some(format!("{wpts}{plus} waypoints"))
    } else {
        Some(format!("{trkpts}{plus} GPS trackpoints"))
    }
}

fn summarize_bt_txt(prefix: &[u8], truncated: bool) -> Option<String> {
    let text = lossy_utf8_prefix(prefix)?;
    let mut total = 0usize;
    let mut paired = 0usize;
    for line in complete_lines(text, truncated) {
        if line.starts_with("MAC\t") {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 5 && cols[0].contains(':') {
            total += 1;
            if cols[3].trim() == "true" {
                paired += 1;
            }
        }
    }
    let plus = if truncated { "+" } else { "" };
    Some(format!("{total}{plus} Bluetooth devices ({paired}{plus} paired)"))
}

fn longest_backtick_run(s: &str) -> usize {
    let mut best = 0usize;
    let mut cur = 0usize;
    for b in s.bytes() {
        if b == b'`' {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

fn md_inline_code(s: &str) -> String {
    let clean: String = s
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            c if c.is_control() => '?',
            c => c,
        })
        .collect();
    let ticks = "`".repeat(longest_backtick_run(&clean) + 1);
    let pad = clean.starts_with('`')
        || clean.ends_with('`')
        || (clean.starts_with(' ') && clean.ends_with(' ') && !clean.trim().is_empty());
    if pad {
        format!("{ticks} {clean} {ticks}")
    } else {
        format!("{ticks}{clean}{ticks}")
    }
}

fn md_fenced_text(s: &str) -> String {
    let fence = "`".repeat(longest_backtick_run(s).max(2) + 1);
    let trimmed = s.trim_end_matches('\n');
    format!("{fence}text\n{trimmed}\n{fence}\n")
}

pub fn escape_md_link_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '[' | ']' | '|' | '`' | '*' | '_' | '<' | '>' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

pub fn encode_md_rel_url(rel_path: &str) -> String {
    let mut out = String::with_capacity(rel_path.len());
    for b in rel_path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

pub fn format_report_markdown(
    session: &str,
    generated_ts: &str,
    commands: &[CommandRecord],
    artifacts: &[ArtifactEntry],
) -> String {
    use std::fmt::Write as _;
    let total_bytes: u64 = artifacts.iter().map(|a| a.size).sum();
    let mut md = String::new();
    let _ = writeln!(&mut md, "# Engagement Session Report: {}", escape_md_link_label(session));
    let _ = writeln!(&mut md);
    let _ = writeln!(&mut md, "- **Session**: {}", md_inline_code(session));
    let _ = writeln!(&mut md, "- **Generated**: {}", md_inline_code(generated_ts));
    let _ = writeln!(&mut md, "- **Commands Logged**: {}", commands.len());
    let _ =
        writeln!(&mut md, "- **Artifacts Collected**: {} ({} bytes)", artifacts.len(), total_bytes);
    let _ = writeln!(&mut md);
    let _ = writeln!(&mut md, "## Command Timeline");
    let _ = writeln!(&mut md);
    if commands.is_empty() {
        let _ = writeln!(&mut md, "_No commands recorded in this session._");
    } else {
        for (idx, cmd) in commands.iter().enumerate() {
            let ts = if cmd.ts.is_empty() { "unknown" } else { cmd.ts.as_str() };
            let dur = match cmd.duration_ms {
                Some(ms) => format!(" ({ms} ms)"),
                None => String::new(),
            };
            let _ = writeln!(
                &mut md,
                "### {}. {} - Exit {}{dur}",
                idx + 1,
                md_inline_code(ts),
                cmd.exit_code
            );
            let _ = writeln!(&mut md);
            let cwd = if cmd.cwd.is_empty() { "unknown" } else { cmd.cwd.as_str() };
            let _ = writeln!(&mut md, "- **CWD**: {}", md_inline_code(cwd));
            let _ = writeln!(&mut md, "- **Command**: {}", md_inline_code(&cmd.cmd));
            if !cmd.output_preview.trim().is_empty() {
                let _ = writeln!(&mut md);
                md.push_str(&md_fenced_text(&cmd.output_preview));
            }
            let _ = writeln!(&mut md);
        }
    }
    let _ = writeln!(&mut md, "## Artifact Manifest");
    let _ = writeln!(&mut md);
    if artifacts.is_empty() {
        let _ = writeln!(&mut md, "_No artifacts captured in this session._");
    } else {
        let _ = writeln!(&mut md, "| Artifact | Size (Bytes) | Summary | SHA-256 |"); // not-a-panel-dimension
        let _ = writeln!(&mut md, "| --- | ---: | --- | --- |");
        for art in artifacts {
            let label = escape_md_link_label(&art.rel_path);
            let url = encode_md_rel_url(&art.rel_path);
            let summary = if art.summary.trim().is_empty() {
                "-".to_string()
            } else {
                escape_md_link_label(&art.summary)
            };
            let _ = writeln!(
                &mut md,
                "| [{label}]({url}) | {} | {summary} | `{}` |",
                art.size, art.sha256
            );
        }
    }
    md
}

pub fn generate_report_in(
    captures_root: &Path,
    session: &str,
    check_sys_vault: bool,
) -> Result<ReportSummary, SessionError> {
    let slug = sanitize_session_name(session)
        .ok_or_else(|| SessionError::InvalidName(session.to_string()))?;
    check_vault_access(captures_root, check_sys_vault)?;
    let session_dir = captures_root.join("sessions").join(slug);
    if !session_dir.is_dir() {
        return Err(SessionError::NotFound(slug.to_string()));
    }
    let commands = match fs::read_to_string(session_dir.join("commands.jsonl")) {
        Ok(text) => parse_commands_jsonl(&text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(map_vault_io(e)),
    };
    let artifacts = collect_artifacts(&session_dir)?;
    let artifact_bytes: u64 = artifacts.iter().map(|a| a.size).sum();
    let generated = rfc3339_utc(now_unix());
    let markdown = format_report_markdown(slug, &generated, &commands, &artifacts);

    let report_path = session_dir.join("REPORT.md");
    let seq = REPORT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = session_dir.join(format!(".REPORT.md.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut out = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp_path)?;
        out.write_all(markdown.as_bytes())?;
        out.sync_all()?;
        fs::rename(&tmp_path, &report_path)?;
        let _ = File::open(&session_dir).and_then(|d| d.sync_all());
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(map_vault_io(err));
    }
    Ok(ReportSummary {
        session: slug.to_string(),
        report_path,
        command_count: commands.len(),
        artifact_count: artifacts.len(),
        artifact_bytes,
    })
}

const SESSION_USAGE: &str = "\
usage: czctl session <start [NAME] | stop | status | report [NAME] | list>

  start [NAME]   start engagement session (default: ops-YYYYMMDD-HHMM)
  stop           stop active session and write REPORT.md
  status         show active session and storage vault status
  report [NAME]  write REPORT.md for NAME or the active session
  list           list sessions in ~/captures/sessions/";

pub fn cli(args: &[String]) -> ExitCode {
    let (captures_root, check_sys_vault) = default_captures_root();
    let hub_path = default_hub_path();
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!("{SESSION_USAGE}");
        return ExitCode::from(2);
    };
    match cmd {
        "-h" | "--help" | "help" => {
            println!("{SESSION_USAGE}");
            ExitCode::SUCCESS
        }
        "start" => {
            if args.len() > 2 {
                eprintln!("{SESSION_USAGE}");
                return ExitCode::from(2);
            }
            let name = args.get(1).map(String::as_str);
            match start_session_in(&captures_root, &hub_path, name, check_sys_vault) {
                Ok(slug) => {
                    let dir = captures_root.join("sessions").join(&slug);
                    println!("ACTIVE {slug} ({})", dir.display());
                    ExitCode::SUCCESS
                }
                Err(SessionError::InvalidName(bad)) => {
                    eprintln!("session: invalid name {bad:?}");
                    ExitCode::from(2)
                }
                Err(e) => {
                    eprintln!("session: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "stop" => {
            if args.len() > 1 {
                eprintln!("{SESSION_USAGE}");
                return ExitCode::from(2);
            }
            match stop_session_in(&captures_root, &hub_path, check_sys_vault) {
                Ok(StopOutcome::AlreadyInactive) => {
                    println!("INACTIVE (no active session)");
                    ExitCode::SUCCESS
                }
                Ok(StopOutcome::Stopped { session, report: Ok(summary) }) => {
                    println!(
                        "STOPPED {session} -> {} ({} cmds, {} artifacts)",
                        summary.report_path.display(),
                        summary.command_count,
                        summary.artifact_count
                    );
                    ExitCode::SUCCESS
                }
                Ok(StopOutcome::Stopped { session, report: Err(err) }) => {
                    eprintln!("STOPPED {session} ({err})");
                    ExitCode::FAILURE
                }
                Err(e) => {
                    eprintln!("session: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "status" => {
            let st = status_in(&captures_root, &hub_path, check_sys_vault);
            if st.vault_locked {
                let active = st.active_session.as_deref().unwrap_or("none");
                println!("{VAULT_LOCKED_BANNER} (active_session: {active})");
            } else if let Some(slug) = st.active_session {
                let rep = if st.has_report { "REPORT.md" } else { "no report" };
                println!(
                    "ACTIVE {slug} (commands: {}, artifacts: {}, bytes: {}, {rep})",
                    st.command_count, st.artifact_count, st.artifact_bytes
                );
            } else {
                println!("INACTIVE");
            }
            ExitCode::SUCCESS
        }
        "report" => {
            if args.len() > 2 {
                eprintln!("{SESSION_USAGE}");
                return ExitCode::from(2);
            }
            let target = match args.get(1) {
                Some(name) => name.clone(),
                None => match active_session_in(&hub_path) {
                    Some(active) => active,
                    None => {
                        eprintln!("session: no active session; pass a session name");
                        return ExitCode::FAILURE;
                    }
                },
            };
            match generate_report_in(&captures_root, &target, check_sys_vault) {
                Ok(summary) => {
                    println!(
                        "REPORT {} ({} cmds, {} artifacts, {} bytes)",
                        summary.report_path.display(),
                        summary.command_count,
                        summary.artifact_count,
                        summary.artifact_bytes
                    );
                    ExitCode::SUCCESS
                }
                Err(SessionError::InvalidName(bad)) => {
                    eprintln!("session: invalid name {bad:?}");
                    ExitCode::from(2)
                }
                Err(e) => {
                    eprintln!("session: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "list" => match list_sessions_in(&captures_root, &hub_path, check_sys_vault) {
            Ok(entries) if entries.is_empty() => {
                println!("No sessions");
                ExitCode::SUCCESS
            }
            Ok(entries) => {
                for e in entries {
                    let mark = if e.active { "*" } else { " " };
                    let rep = if e.has_report { "REPORT.md" } else { "-" };
                    println!(
                        "{mark} {}  cmds={}  artifacts={}  bytes={}  {rep}",
                        e.name, e.command_count, e.artifact_count, e.artifact_bytes
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("session: {e}");
                ExitCode::FAILURE
            }
        },
        other => {
            eprintln!("session: unknown subcommand {other:?}\n{SESSION_USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(feature = "slint")]
pub fn menu_summary() -> String {
    if super::render_demo::on() {
        return "ops-20261222-1643".into();
    }
    if cz_hub::vault::state() == cz_hub::vault::State::Locked {
        return VAULT_LOCKED_BANNER.into();
    }
    let hub_path = default_hub_path();
    active_session_in(&hub_path).unwrap_or_else(|| "OFF".into())
}

#[cfg(feature = "slint")]
pub struct SessionScreen {
    status: SessionStatus,
    sessions: Vec<SessionEntry>,
    /// 0 is a new session, `i` is `sessions[i - 1]`.
    target_idx: usize,
    notice: Option<String>,
    dirty: std::cell::Cell<bool>,
    captures_root: PathBuf,
    hub_path: PathBuf,
    check_sys_vault: bool,
}

#[cfg(feature = "slint")]
impl SessionScreen {
    pub fn open() -> Self {
        let (captures_root, check_sys_vault) = default_captures_root();
        Self::open_in(captures_root, default_hub_path(), check_sys_vault)
    }

    fn open_in(captures_root: PathBuf, hub_path: PathBuf, check_sys_vault: bool) -> Self {
        let mut s = Self {
            status: SessionStatus {
                vault_locked: false,
                active_session: None,
                command_count: 0,
                artifact_count: 0,
                artifact_bytes: 0,
                has_report: false,
            },
            sessions: Vec::new(),
            target_idx: 0,
            notice: None,
            dirty: std::cell::Cell::new(true),
            captures_root,
            hub_path,
            check_sys_vault,
        };
        s.refresh();
        let active = s.status.active_session.clone();
        s.select(active.as_deref());
        s
    }

    /// The row of session `name`, or the new one.
    fn select(&mut self, name: Option<&str>) {
        let at = name.and_then(|name| self.sessions.iter().position(|e| e.name == name));
        self.target_idx = at.map_or(0, |at| at + 1);
        self.dirty.set(true);
    }

    /// Reads the sessions again. The same one stays selected, also in another place.
    pub fn refresh(&mut self) {
        let selected = self.selected_existing().map(|e| e.name.clone());
        self.read();
        self.select(selected.as_deref());
    }

    fn read(&mut self) {
        if super::render_demo::on() {
            self.status = SessionStatus {
                vault_locked: false,
                active_session: Some("ops-20261222-1643".into()),
                command_count: 14,
                artifact_count: 5,
                artifact_bytes: 3420,
                has_report: true,
            };
            self.sessions = vec![SessionEntry {
                name: "ops-20261222-1643".into(),
                active: true,
                command_count: 14,
                artifact_count: 5,
                artifact_bytes: 3420,
                has_report: true,
                modified_unix: 0,
            }];
            return;
        }
        self.status = status_in(&self.captures_root, &self.hub_path, self.check_sys_vault);
        self.sessions = list_sessions_in(&self.captures_root, &self.hub_path, self.check_sys_vault)
            .unwrap_or_default();
    }

    pub fn take_dirty(&self) -> bool {
        self.dirty.replace(false)
    }

    pub fn is_active(&self) -> bool {
        self.status.active_session.is_some()
    }

    pub fn selected_existing(&self) -> Option<&SessionEntry> {
        self.target_idx.checked_sub(1).and_then(|i| self.sessions.get(i))
    }

    pub fn step_target(&mut self, forward: bool) -> bool {
        let count = self.sessions.len() + 1;
        if count <= 1 {
            return false;
        }
        let next = if forward {
            (self.target_idx + 1).min(count - 1)
        } else {
            self.target_idx.saturating_sub(1)
        };
        if next == self.target_idx {
            return false;
        }
        self.target_idx = next;
        self.dirty.set(true);
        true
    }

    pub fn chevron_ends(&self) -> (bool, bool) {
        let count = self.sessions.len() + 1;
        if count <= 1 {
            (true, true)
        } else {
            (self.target_idx == 0, self.target_idx + 1 >= count)
        }
    }

    pub fn start_with_name(&mut self, custom: Option<&str>) {
        let chosen: Option<String> = match custom.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => Some(name.to_string()),
            None => self.selected_existing().map(|e| e.name.clone()),
        };
        match start_session_in(
            &self.captures_root,
            &self.hub_path,
            chosen.as_deref(),
            self.check_sys_vault,
        ) {
            Ok(slug) => self.notice = Some(format!("Started {slug}")),
            Err(SessionError::VaultLocked) => self.notice = Some(VAULT_LOCKED_BANNER.into()),
            Err(e) => self.notice = Some(e.to_string()),
        }
        self.refresh();
        if let Some(active) = self.status.active_session.clone() {
            self.select(Some(&active));
        }
    }

    pub fn stop_active(&mut self) {
        match stop_session_in(&self.captures_root, &self.hub_path, self.check_sys_vault) {
            Ok(StopOutcome::AlreadyInactive) => self.notice = Some("No active session".into()),
            Ok(StopOutcome::Stopped { session, report: Ok(_) }) => {
                self.notice = Some(format!("Stopped {session}, wrote REPORT.md"));
            }
            Ok(StopOutcome::Stopped { session, report: Err(SessionError::VaultLocked) }) => {
                self.notice = Some(format!("Stopped {session} ({VAULT_LOCKED_BANNER})"));
            }
            Ok(StopOutcome::Stopped { session, report: Err(e) }) => {
                self.notice = Some(format!("Stopped {session}: {e}"));
            }
            Err(e) => self.notice = Some(e.to_string()),
        }
        self.refresh();
    }

    pub fn write_report(&mut self) {
        let Some(slug) = self.selected_existing().map(|e| e.name.clone()) else {
            self.notice = Some("Select or start a session first".into());
            self.dirty.set(true);
            return;
        };
        match generate_report_in(&self.captures_root, &slug, self.check_sys_vault) {
            Ok(summary) => {
                self.notice = Some(format!(
                    "REPORT.md: {} cmds, {} files",
                    summary.command_count, summary.artifact_count
                ));
            }
            Err(SessionError::VaultLocked) => self.notice = Some(VAULT_LOCKED_BANNER.into()),
            Err(e) => self.notice = Some(e.to_string()),
        }
        self.refresh();
    }

    pub fn buttons(&self) -> [&'static str; 5] {
        let slot1 = if self.is_active() { "Ferry" } else { "Name" };
        let slot3 = if self.selected_existing().is_some() { "Report" } else { "" };
        let slot4 = if self.is_active() { "Stop" } else { "Start" };
        ["Back", slot1, "", slot3, slot4]
    }

    pub fn rows(&self) -> Vec<flipper_ui::ui::DetailRow> {
        use flipper_ui::ui::DetailRow;
        let row = |label: &str, value: &str| DetailRow {
            kind: 0,
            label: label.into(),
            value: value.into(),
            percent: 0,
            dim: false,
        };
        let dim = |label: &str, value: &str| DetailRow { dim: true, ..row(label, value) };
        let divider = || DetailRow { kind: 1, ..row("", "") };

        let mut out = Vec::new();
        let state_str = if self.status.vault_locked {
            VAULT_LOCKED_BANNER
        } else if self.status.active_session.is_some() {
            "ACTIVE"
        } else {
            "INACTIVE"
        };
        out.push(row("Status", state_str));
        out.push(row("Active", self.status.active_session.as_deref().unwrap_or("None")));

        let target_label = match self.selected_existing() {
            Some(entry) => entry.name.clone(),
            None => format!("New ({})", default_session_slug()),
        };
        if self.sessions.is_empty() {
            out.push(row("Target", &target_label));
        } else {
            out.push(DetailRow { kind: 4, ..row("Target", &target_label) });
        }

        if let Some(entry) = self.selected_existing() {
            out.push(row("Commands", &entry.command_count.to_string()));
            out.push(row(
                "Artifacts",
                &format!("{} ({} B)", entry.artifact_count, entry.artifact_bytes),
            ));
            out.push(row("Report", if entry.has_report { "REPORT.md ready" } else { "Not built" }));
        } else {
            // It has none of these before it starts.
            out.extend(["Commands", "Artifacts", "Report"].map(|label| dim(label, "-")));
        }

        if let Some(msg) = &self.notice {
            out.push(divider());
            out.push(DetailRow { kind: 3, label: msg.as_str().into(), ..row("", "") });
        }

        if !self.sessions.is_empty() {
            out.push(divider());
            out.push(DetailRow { kind: 5, label: "Saved Sessions".into(), ..row("", "") });
            for entry in &self.sessions {
                let tag = if entry.active {
                    format!("* {}c/{}f", entry.command_count, entry.artifact_count)
                } else {
                    format!("{}c/{}f", entry.command_count, entry.artifact_count)
                };
                out.push(dim(&entry.name, &tag));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("cz-session-test-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(feature = "slint")]
    #[test]
    fn the_screen_keeps_its_session_and_shows_nothing_for_a_new_one() {
        let dir = temp_dir("screen");
        let mut screen = SessionScreen::open_in(dir.join("captures"), dir.join("hub.json"), false);
        let selected = |s: &SessionScreen| s.selected_existing().map(|e| e.name.clone());
        let values = |s: &SessionScreen| {
            let rows = s.rows();
            ["Commands", "Artifacts", "Report"]
                .map(|label| rows.iter().find(|r| r.label == label).unwrap().value.to_string())
        };
        assert_eq!(selected(&screen), None);
        assert_eq!(values(&screen), ["-", "-", "-"]);

        screen.start_with_name(Some("older"));
        assert_eq!(selected(&screen).as_deref(), Some("older"));
        screen.stop_active();
        assert_eq!(selected(&screen).as_deref(), Some("older"), "it stays after the stop");
        screen.start_with_name(Some("active"));
        assert_eq!(selected(&screen).as_deref(), Some("active"));
        let notes = dir.join("captures/sessions/active/artifacts/notes");
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join("a.md"), "four").unwrap();
        screen.refresh();
        assert_eq!(values(&screen)[1], "1 (4 B)");

        while screen.step_target(false) {}
        assert_eq!(selected(&screen), None);
        assert_eq!(values(&screen), ["-", "-", "-"], "not those of the active session");
        assert_eq!(screen.buttons()[3], "");

        while selected(&screen).as_deref() != Some("older") {
            assert!(screen.step_target(true));
        }
        screen.write_report();
        assert_eq!(selected(&screen).as_deref(), Some("older"), "{:?}", screen.notice);
        assert_eq!(values(&screen)[2], "REPORT.md ready");
        // QR Ferry can be open for long: what came since is there after it.
        fs::write(notes.join("b.md"), "four").unwrap();
        screen.refresh();
        assert_eq!(selected(&screen).as_deref(), Some("older"));
        let active = screen.sessions.iter().find(|e| e.active).unwrap();
        assert_eq!(active.artifact_count, 2);

        fs::remove_dir_all(dir.join("captures/sessions/older")).unwrap();
        screen.refresh();
        assert_eq!(selected(&screen), None);
        let again = SessionScreen::open_in(dir.join("captures"), dir.join("hub.json"), false);
        assert_eq!(selected(&again).as_deref(), Some("active"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn session_name_sanitization_rejects_traversal_and_leading_dot() {
        for bad in [
            "",
            "   ",
            ".",
            "..",
            "../etc",
            "a/b",
            "a\\b",
            ".hidden",
            "bad..name",
            "has space",
            "line\nbreak",
            "tab\there",
        ] {
            assert_eq!(sanitize_session_name(bad), None, "should reject {bad:?}");
        }
        assert!(sanitize_session_name(&"a".repeat(MAX_SESSION_NAME_LEN + 1)).is_none());
        for good in ["ops-20261222-1643", "client_alpha-01", "eng.2026-1"] {
            assert_eq!(sanitize_session_name(good), Some(good));
        }
        let slug = default_session_slug();
        assert!(slug.starts_with("ops-"));
        assert_eq!(sanitize_session_name(&slug), Some(slug.as_str()));
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn targets_json_atomic_active_session_preserves_fields() {
        let dir = temp_dir("hub");
        let caps = dir.join("captures");
        let hub_path = dir.join("cz-targets.json");

        let seed = r#"{
  "version": 1,
  "updated_at": 1796311800,
  "active_interface": "wlan0",
  "targets": [
    { "kind": "cidr", "value": "10.0.20.0/24", "src": "cz-jack", "meta": "Corp VLAN", "ts": 1796311800 },
    { "kind": "host", "value": "10.0.20.1", "src": "cz-jack", "meta": "Gateway", "ts": 1796311800 }
  ]
}"#;
        fs::write(&hub_path, seed).unwrap();

        let slug = start_session_in(&caps, &hub_path, Some("eng-alpha"), false).unwrap();
        assert_eq!(slug, "eng-alpha");
        let art_dir = caps.join("sessions/eng-alpha/artifacts");
        assert!(art_dir.is_dir());
        assert_eq!(fs::metadata(&art_dir).unwrap().permissions().mode() & 0o777, 0o700);

        let after_start = cz_hub::Hub::at(&hub_path).read();
        assert_eq!(after_start.version, 1);
        assert_eq!(after_start.active_session.as_deref(), Some("eng-alpha"));
        assert_eq!(after_start.active_interface.as_deref(), Some("wlan0"));
        assert_eq!(after_start.recent_targets.len(), 2);
        assert_eq!(after_start.recent_targets[0].value, "10.0.20.0/24");

        let leftover: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftover.is_empty(), "leftover tmp files: {leftover:?}");

        {
            let _g = ENV_LOCK.lock().unwrap();
            let prev = std::env::var_os("CZ_HUB_PATH");
            std::env::set_var("CZ_HUB_PATH", &hub_path);
            assert_eq!(default_hub_path(), hub_path);
            assert_eq!(active_session_in(&default_hub_path()).as_deref(), Some("eng-alpha"));
            match prev {
                Some(v) => std::env::set_var("CZ_HUB_PATH", v),
                None => std::env::remove_var("CZ_HUB_PATH"),
            }
        }

        let stopped = stop_session_in(&caps, &hub_path, false).unwrap();
        assert!(
            matches!(stopped, StopOutcome::Stopped { ref session, report: Ok(_) } if session == "eng-alpha")
        );
        let after_stop = cz_hub::Hub::at(&hub_path).read();
        assert_eq!(after_stop.version, 1);
        assert_eq!(after_stop.active_session, None);
        assert_eq!(after_stop.active_interface.as_deref(), Some("wlan0"));
        assert_eq!(after_stop.recent_targets.len(), 2);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn locked_vault_eperm_surfaces_vault_locked_without_tmp_fallback() {
        assert!(is_vault_locked_io(&io::Error::from_raw_os_error(libc::EPERM)));
        assert!(is_vault_locked_io(&io::Error::from(io::ErrorKind::PermissionDenied)));
        assert!(is_vault_locked_io(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            cz_hub::vault::LOCKED
        )));
        assert!(!is_vault_locked_io(&io::Error::from(io::ErrorKind::NotFound)));

        if unsafe { libc::geteuid() } != 0 {
            let dir = temp_dir("locked");
            let caps = dir.join("captures");
            let hub_path = dir.join("cz-targets.json");
            fs::create_dir_all(&caps).unwrap();
            fs::set_permissions(&caps, fs::Permissions::from_mode(0o555)).unwrap();

            let err = start_session_in(&caps, &hub_path, Some("locked-op"), false).unwrap_err();
            assert!(err.is_vault_locked(), "expected VaultLocked, got {err:?}");
            assert!(err.to_string().contains(VAULT_LOCKED_BANNER));
            assert_eq!(active_session_in(&hub_path), None);

            let st = status_in(&caps, &hub_path, false);
            assert!(st.vault_locked);
            assert!(!Path::new("/var/tmp/locked-op").exists());

            fs::set_permissions(&caps, fs::Permissions::from_mode(0o755)).unwrap();
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn report_md_relative_links_escaping_and_empty_sessions() {
        let dir = temp_dir("report");
        let caps = dir.join("captures");
        let hub_path = dir.join("cz-targets.json");

        start_session_in(&caps, &hub_path, Some("empty-op"), false).unwrap();
        let empty = generate_report_in(&caps, "empty-op", false).unwrap();
        assert_eq!(empty.command_count, 0);
        assert_eq!(empty.artifact_count, 0);
        let empty_md = fs::read_to_string(&empty.report_path).unwrap();
        assert!(empty_md.contains("_No commands recorded in this session._"));
        assert!(empty_md.contains("_No artifacts captured in this session._"));
        assert_eq!(fs::metadata(&empty.report_path).unwrap().permissions().mode() & 0o777, 0o600);

        start_session_in(&caps, &hub_path, Some("rich-op"), false).unwrap();
        let sdir = caps.join("sessions/rich-op");
        let jsonl = concat!(
            "{\"ts\":\"2026-12-22T08:00:00Z\",\"cwd\":\"/tmp/work\",\"cmd\":\"echo `hi` | grep hi\",\"exit_code\":0,\"duration_ms\":42,\"output_preview\":\"line1\\n```\\nfenced\\n```\"}\n",
            "not-valid-json-line\n",
            "{\"ts\":\"2026-12-22T08:01:00Z\",\"cwd\":\"/tmp\",\"cmd\":\"false\",\"exit_code\":1,\"duration_ms\":null,\"output_preview\":\"\"}\n"
        );
        fs::write(sdir.join("commands.jsonl"), jsonl).unwrap();

        let tricky = sdir.join("artifacts/notes/scan [1] (tcp)#sec.log");
        fs::write(&tricky, b"abc").unwrap();
        let sub = sdir.join("artifacts/jack/link.txt");
        fs::create_dir_all(sub.parent().unwrap()).unwrap();
        fs::write(&sub, b"ok").unwrap();

        let summary = generate_report_in(&caps, "rich-op", false).unwrap();
        assert_eq!(summary.command_count, 2);
        assert_eq!(summary.artifact_count, 2);
        assert_eq!(summary.artifact_bytes, 5);

        let md = fs::read_to_string(&summary.report_path).unwrap();
        assert!(md.contains("````text\nline1\n```\nfenced\n```\n````"));
        assert!(md.contains("``echo `hi` | grep hi``"));
        assert!(md.contains("artifacts/notes/scan%20%5B1%5D%20%28tcp%29%23sec.log"));
        assert!(md.contains(r"artifacts/notes/scan \[1\] (tcp)#sec.log"));
        assert!(md.contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert!(!md.contains(&caps.to_string_lossy().to_string()));

        let leftover: Vec<_> = fs::read_dir(&sdir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftover.is_empty());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn report_summarizes_rf_nfc_artifacts_and_bounds_malformed_or_oversized_inputs() {
        let dir = temp_dir("rf-summaries");
        let caps = dir.join("captures");
        let hub_path = dir.join("cz-targets.json");
        start_session_in(&caps, &hub_path, Some("rf-op"), false).unwrap();
        let art = caps.join("sessions/rf-op/artifacts");

        let nfc_dir = art.join("cz-nfc");
        fs::create_dir_all(&nfc_dir).unwrap();
        let mut ntag = String::from(
            "Filetype: Flipper NFC device\n\
             Version: 4\n\
             Device type: NTAG/Ultralight\n\
             UID: 04 A1 B2 C3 D4 E5 F6\n\
             NTAG/Ultralight type: NTAG213\n\
             Pages total: 45\n\
             Pages read: 45\n\
             Page 0: 04 A1 B2 55\n\
             Page 1: C3 D4 E5 F6\n\
             Page 2: 00 00 00 00\n\
             Page 3: E1 10 12 00\n\
             Page 4: 03 0D D1 01\n\
             Page 5: 09 55 04 6B\n\
             Page 6: 61 6C 69 2E\n\
             Page 7: 6F 72 67 FE\n",
        );
        for p in 8..41 {
            ntag.push_str(&format!("Page {p}: 00 00 00 00\n"));
        }
        ntag.push_str("Page 41: 00 00 00 20\nPage 42: 80 00 00 00\nPage 43: 00 00 00 00\nPage 44: 00 00 00 00\n");
        fs::write(nfc_dir.join("badge.nfc"), ntag).unwrap();

        let mut mini_mfd = vec![0u8; MFD_MINI_BYTES];
        mini_mfd[..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        fs::write(nfc_dir.join("mini.mfd"), &mini_mfd).unwrap();

        let wsc_type = b"application/vnd.wfa.wsc";
        let mut ndef_wsc = vec![0xD2, wsc_type.len() as u8, 4];
        ndef_wsc.extend_from_slice(wsc_type);
        ndef_wsc.extend_from_slice(&[0x10, 0x45, 0x00, 0x00]);
        fs::write(nfc_dir.join("wifi.ndef"), &ndef_wsc).unwrap();

        let sub_dir = art.join("cz-subghz");
        fs::create_dir_all(&sub_dir).unwrap();
        let mut ook = String::from(
            ";pulse data\n;version 1\n;ook 8 pulses\n;freq1 433920000\n;samplerate 250000\n",
        );
        for _ in 0..8 {
            ook.push_str("350 1050\n");
        }
        fs::write(sub_dir.join("fob.ook"), ook).unwrap();
        fs::write(
            sub_dir.join("fob.sub"),
            "Filetype: Flipper SubGhz RAW File\nVersion: 1\nFrequency: 315000000\nProtocol: RAW\nRAW_Data: 400 -1200 400 -1200 1200 -400 400 -1200\n",
        )
        .unwrap();
        fs::write(
            sub_dir.join("decoded.json"),
            r#"{"freq_hz":433920000,"profile":{"pulse_count":36,"te_us":488},"rtl433":{"model":"Nexus-TH"}}"#,
        )
        .unwrap();

        let lora_dir = art.join("cz-loramon");
        fs::create_dir_all(&lora_dir).unwrap();
        let mut pcap = Vec::new();
        pcap.extend_from_slice(&0xa1b2_c3d4u32.to_le_bytes());
        pcap.extend_from_slice(&2u16.to_le_bytes());
        pcap.extend_from_slice(&4u16.to_le_bytes());
        pcap.extend_from_slice(&0i32.to_le_bytes());
        pcap.extend_from_slice(&0u32.to_le_bytes());
        pcap.extend_from_slice(&512u32.to_le_bytes());
        pcap.extend_from_slice(&270u32.to_le_bytes());
        // LoRaWAN Unconfirmed Data Up from 0x26011234
        let phy1 = [0x40u8, 0x34, 0x12, 0x01, 0x26, 0x00, 0x01, 0x00, 0x01, 0xAA];
        let pkt1_len = (15 + phy1.len()) as u32;
        pcap.extend_from_slice(&1_796_311_800u32.to_le_bytes());
        pcap.extend_from_slice(&0u32.to_le_bytes());
        pcap.extend_from_slice(&pkt1_len.to_le_bytes());
        pcap.extend_from_slice(&pkt1_len.to_le_bytes());
        pcap.extend_from_slice(&[
            0, 0, 0, 15, 0x35, 0xE0, 0xD7, 0x60, 1, 7, 80, 0xFF, 80, 24, 0x34,
        ]);
        pcap.extend_from_slice(&phy1);
        // Meshtastic from 0x9a44c210
        let phy2 = [0xFFu8, 0xFF, 0xFF, 0xFF, 0x10, 0xC2, 0x44, 0x9A, 0x01, 0x02];
        let pkt2_len = (15 + phy2.len()) as u32;
        pcap.extend_from_slice(&1_796_311_801u32.to_le_bytes());
        pcap.extend_from_slice(&0u32.to_le_bytes());
        pcap.extend_from_slice(&pkt2_len.to_le_bytes());
        pcap.extend_from_slice(&pkt2_len.to_le_bytes());
        pcap.extend_from_slice(&[
            0, 0, 0, 15, 0x36, 0x0E, 0x3D, 0x58, 2, 11, 85, 0xFF, 85, 32, 0x2B,
        ]);
        pcap.extend_from_slice(&phy2);
        fs::write(lora_dir.join("capture.pcap"), &pcap).unwrap();

        let mesh_dir = art.join("cz-mesh");
        fs::create_dir_all(&mesh_dir).unwrap();
        fs::write(
            mesh_dir.join("mesh_1.jsonl"),
            "{\"type\":\"meta\",\"region\":\"US\",\"nodes_count\":3,\"chat_count\":2}\n\
             {\"type\":\"node\",\"id\":\"!9a44c210\"}\n",
        )
        .unwrap();

        let radio_dir = art.join("cz-radio");
        fs::create_dir_all(&radio_dir).unwrap();
        fs::write(
            radio_dir.join("ism_433.jsonl"),
            "{\"model\":\"Acurite-Tower\",\"id\":4021}\n{\"model\":\"Acurite-Tower\",\"id\":4021}\n",
        )
        .unwrap();
        fs::write(
            radio_dir.join("sweep_fm.csv"),
            "2026-12-28, 14:00:00, 88000000, 108000000, 500000, 10, -62.0, -35.5\n",
        )
        .unwrap();

        let wd_dir = art.join("cz-wardrive");
        fs::create_dir_all(&wd_dir).unwrap();
        fs::write(
            wd_dir.join("wardrive_1.wiglecsv"),
            "WigleWifi-1.4,appRelease=1.0\nMAC,SSID,AuthMode,FirstSeen,Channel,RSSI,CurrentLatitude,CurrentLongitude,AltitudeMeters,AccuracyMeters,Type\nAA:BB:CC:DD:EE:01,Corp,[WPA2],2026-12-21 10:00:00,6,-55,,,,,WIFI\nAA:BB:CC:DD:EE:02,Tag,[BLE],2026-12-21 10:00:01,0,-72,,,,,BLE\n",
        )
        .unwrap();
        fs::write(
            wd_dir.join("wardrive_1.gpx"),
            "<?xml version=\"1.0\"?><gpx version=\"1.1\"><trk><trkseg><trkpt lat=\"37.1\" lon=\"-122.1\"></trkpt><trkpt lat=\"37.2\" lon=\"-122.2\"></trkpt></trkseg></trk></gpx>",
        )
        .unwrap();

        let bt_dir = art.join("cz-bt");
        fs::create_dir_all(&bt_dir).unwrap();
        fs::write(
            bt_dir.join("bt_devices_1.txt"),
            "MAC\tNAME\tRSSI\tPAIRED\tCONNECTED\tUUIDS\nAA:BB:CC:DD:EE:11\tKbd\t-50dBm\ttrue\tfalse\t3\nAA:BB:CC:DD:EE:22\tTag\t-78dBm\tfalse\tfalse\t1\n",
        )
        .unwrap();

        // Damaged, and larger than the 64 KiB that are read
        fs::write(nfc_dir.join("corrupt.nfc"), [0xFF, 0x00, 0xFE, 0x12, 0x34]).unwrap();
        let mut huge_radio = String::new();
        for i in 0..2_200 {
            huge_radio.push_str(&format!(
                "{{\"model\":\"Sensor-X\",\"id\":{},\"pad\":\"012345678901234567890123456789\"}}\n",
                i % 5
            ));
        }
        assert!(huge_radio.len() > MAX_SUMMARY_READ_BYTES * 2);
        fs::write(radio_dir.join("ism_huge.jsonl"), &huge_radio).unwrap();

        let rep = generate_report_in(&caps, "rf-op", false).unwrap();
        let md = fs::read_to_string(&rep.report_path).unwrap();

        assert!(md.contains("NTAG213 UID 04:A1:B2:C3:D4:E5:F6, 45/45p, R+W-Pwd p32, 1 NDEF (URI)"));
        assert!(md.contains("MIFARE Classic Mini UID DE:AD:BE:EF, 5/5 sectors"));
        assert!(md.contains("1 NDEF record (Wi-Fi WSC)"));
        assert!(md.contains("433.92 MHz OOK, 8 pulses, Te 350 us"));
        assert!(md.contains("315.00 MHz RAW, 4 pulses, Te 400 us"));
        assert!(md.contains("433.92 MHz OOK, Nexus-TH"));
        assert!(md.contains("2 frames (1 LoRaWAN, 1 Meshtastic, 2 senders)"));
        assert!(md.contains("Region US, 3 nodes, 2 chat messages"));
        assert!(md.contains("2 ISM events, 1 devices (Acurite-Tower)"));
        assert!(md.contains("2 sweep bins (88.00 to 108.00 MHz, peak -35.5 dB)"));
        assert!(md.contains("1 Wi-Fi APs, 1 BLE devices"));
        assert!(md.contains("2 GPS trackpoints"));
        assert!(md.contains("2 Bluetooth devices (1 paired)"));
        assert!(md.contains("corrupt.nfc) | 5 | - |"));
        assert!(md.contains("+ ISM events, 5+ devices (Sensor-X)"));

        fs::remove_dir_all(&dir).unwrap();
    }
}
