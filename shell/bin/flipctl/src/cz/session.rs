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
                out.push(ArtifactEntry { rel_path: rel, size: meta.len(), sha256 });
            }
        }
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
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
        let _ = writeln!(&mut md, "| Artifact | Size (Bytes) | SHA-256 |"); // not-a-panel-dimension
        let _ = writeln!(&mut md, "| --- | ---: | --- |");
        for art in artifacts {
            let label = escape_md_link_label(&art.rel_path);
            let url = encode_md_rel_url(&art.rel_path);
            let _ = writeln!(&mut md, "| [{label}]({url}) | {} | `{}` |", art.size, art.sha256);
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
}

#[cfg(feature = "slint")]
impl SessionScreen {
    pub fn open() -> Self {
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
        };
        s.refresh();
        s
    }

    pub fn refresh(&mut self) {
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
            self.target_idx = 1;
            self.dirty.set(true);
            return;
        }
        let (captures_root, check_sys_vault) = default_captures_root();
        let hub_path = default_hub_path();
        self.status = status_in(&captures_root, &hub_path, check_sys_vault);
        self.sessions =
            list_sessions_in(&captures_root, &hub_path, check_sys_vault).unwrap_or_default();
        let max_idx = self.sessions.len();
        if let Some(active) = self.status.active_session.as_deref() {
            if let Some(pos) = self.sessions.iter().position(|e| e.name == active) {
                self.target_idx = pos + 1;
            }
        } else if self.target_idx > max_idx {
            self.target_idx = 0;
        }
        self.dirty.set(true);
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
        let (captures_root, check_sys_vault) = default_captures_root();
        let hub_path = default_hub_path();
        let chosen: Option<String> = match custom.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => Some(name.to_string()),
            None => self.selected_existing().map(|e| e.name.clone()),
        };
        match start_session_in(&captures_root, &hub_path, chosen.as_deref(), check_sys_vault) {
            Ok(slug) => self.notice = Some(format!("Started {slug}")),
            Err(SessionError::VaultLocked) => self.notice = Some(VAULT_LOCKED_BANNER.into()),
            Err(e) => self.notice = Some(e.to_string()),
        }
        self.refresh();
    }

    pub fn stop_active(&mut self) {
        let (captures_root, check_sys_vault) = default_captures_root();
        let hub_path = default_hub_path();
        match stop_session_in(&captures_root, &hub_path, check_sys_vault) {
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
        let (captures_root, check_sys_vault) = default_captures_root();
        let target = self
            .selected_existing()
            .map(|e| e.name.clone())
            .or_else(|| self.status.active_session.clone());
        let Some(slug) = target else {
            self.notice = Some("Select or start a session first".into());
            self.dirty.set(true);
            return;
        };
        match generate_report_in(&captures_root, &slug, check_sys_vault) {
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
        let has_report_target =
            self.selected_existing().is_some() || self.status.active_session.is_some();
        let slot3 = if has_report_target { "Report" } else { "" };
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
            out.push(row("Commands", &self.status.command_count.to_string()));
            out.push(row(
                "Artifacts",
                &format!("{} ({} B)", self.status.artifact_count, self.status.artifact_bytes),
            ));
            out.push(row(
                "Report",
                if self.status.has_report { "REPORT.md ready" } else { "Not built" },
            ));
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
}
