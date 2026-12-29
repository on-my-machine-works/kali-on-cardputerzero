//! How `cz-mesh`, `cz-mesh-pipe` and czctl share the one connection that `meshtasticd` serves.
//! A second client would end the connection of the first. In `/run/user/<uid>`:
//!
//! * `cz-mesh-status.json`: who has the connection, or is about to take it, and how many texts
//!   nobody has read. czctl shows that number.
//! * `cz-mesh-outbox.sock`: `cz-mesh` sends what comes in here on its own connection.
//! * `cz-mesh-inbox.jsonl`: the texts that `cz-mesh-pipe` took from the service, for the chat of
//!   `cz-mesh`. The service gives each text to one client only.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::proto::FromRadioMsg;

pub const STATUS: &str = "cz-mesh-status.json";
pub const OUTBOX: &str = "cz-mesh-outbox.sock";
pub const INBOX: &str = "cz-mesh-inbox.jsonl";
pub const INBOX_DRAIN: &str = "cz-mesh-inbox.jsonl.drain";
pub const LOCK: &str = "cz-mesh-link.lock";
/// The most that fits in one packet of the mesh, with room for its header.
pub const MAX_TEXT_BYTES: usize = 230;
/// As many as the chat keeps.
const INBOX_TEXTS: usize = 64;
/// A text of 230 control characters is six times as long in JSON.
const MAX_LINE: u64 = 2048;
const MAX_INBOX: u64 = INBOX_TEXTS as u64 * MAX_LINE;
const LOCK_WAIT: Duration = Duration::from_secs(2);
const CONNECT_WAIT: Duration = Duration::from_millis(300);

fn euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() }
}

fn pinned(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn open_owned_dir_for_uid(dir: &Path, expected_uid: u32) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)?;
    let meta = f.metadata()?;
    if !meta.is_dir() || meta.uid() != expected_uid {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(f)
}

fn open_owned_dir(dir: &Path) -> io::Result<File> {
    open_owned_dir_for_uid(dir, euid())
}

pub fn read_owned_nofollow(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    read_owned_nofollow_for_uid(path, max, euid()).map(|(buf, _)| buf)
}

fn read_owned_nofollow_for_uid(
    path: &Path,
    max: u64,
    expected_uid: u32,
) -> io::Result<(Vec<u8>, u64)> {
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    if meta.uid() != expected_uid {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "foreign file owner",
        ));
    }
    let mut buf = Vec::with_capacity(meta.len().min(max) as usize);
    (&mut f).take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("file exceeds {max} B limit"),
        ));
    }
    Ok((buf, meta.ino()))
}

fn atomic_write_in_dir(dir: &File, filename: &str, bytes: &[u8]) -> io::Result<()> {
    if Path::new(filename).file_name() != Some(filename.as_ref()) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let base = pinned(dir);
    let to = base.join(filename);
    if let Ok(meta) = fs::symlink_metadata(&to) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
        if meta.uid() != euid() {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = base.join(format!(".{filename}.tmp.{}.{seq}", std::process::id()));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)?;
    let result = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, &to)?;
        dir.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn with_link_lock<T>(dir: &Path, f: impl FnOnce(&File) -> io::Result<T>) -> io::Result<T> {
    let dir_file = open_owned_dir(dir)?;
    let lock_path = pinned(&dir_file).join(LOCK);
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&lock_path)?;
    let meta = lock_file.metadata()?;
    if !meta.is_file() || meta.uid() != euid() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    if meta.mode() & 0o777 != 0o600 {
        lock_file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        // SAFETY: `lock_file` is an open descriptor owned for the duration of this scope.
        let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if !matches!(
            err.raw_os_error(),
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
        ) {
            return Err(err);
        }
        if Instant::now() >= deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(5));
    }
    let out = f(&dir_file);
    let _ = lock_file;
    out
}

/// Not `$XDG_RUNTIME_DIR`: czctl gives the apps that it starts another one. Tests set
/// `CZ_RUNTIME_DIR`.
pub fn shared_dir() -> io::Result<PathBuf> {
    let uid = euid();
    let dir = std::env::var_os("CZ_RUNTIME_DIR")
        .filter(|s| !s.is_empty())
        .map_or_else(|| PathBuf::from(format!("/run/user/{uid}")), PathBuf::from);
    let _ = open_owned_dir_for_uid(&dir, uid)?;
    Ok(dir)
}

fn epoch_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkStatus {
    pub unread: u32,
    /// The packet number of the last text that was counted.
    pub last_id: u32,
    /// The process that has the connection. 0 is nobody.
    pub holder_pid: u32,
    pub updated_s: u64,
}

impl LinkStatus {
    fn read_in_dir(dir: &File) -> Self {
        read_owned_nofollow(&pinned(dir).join(STATUS), 1024)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    pub fn read(dir: &Path) -> Self {
        open_owned_dir(dir)
            .ok()
            .map(|d| Self::read_in_dir(&d))
            .unwrap_or_default()
    }

    fn update_in_dir(dir: &File, change: impl FnOnce(&mut Self)) -> io::Result<Self> {
        let before = Self::read_in_dir(dir);
        let mut now = before.clone();
        change(&mut now);
        if now != before {
            now.updated_s = epoch_now();
            atomic_write_in_dir(dir, STATUS, &serde_json::to_vec(&now)?)?;
        }
        Ok(now)
    }

    /// Changes the file, if `change` does something.
    pub fn update(dir: &Path, change: impl FnOnce(&mut Self)) -> io::Result<Self> {
        with_link_lock(dir, |dir_file| Self::update_in_dir(dir_file, change))
    }

    pub fn remove(dir: &Path) {
        let _ = with_link_lock(dir, |dir_file| {
            match fs::remove_file(pinned(dir_file).join(STATUS)) {
                Ok(()) => dir_file.sync_all(),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            }
        });
    }

    pub fn claim(&mut self) {
        self.holder_pid = std::process::id();
    }

    /// Another program can have the connection by now.
    pub fn release(&mut self) {
        if self.holder_pid == std::process::id() {
            self.holder_pid = 0;
        }
    }

    /// Counts a text that came in, once.
    pub fn count(&mut self, id: u32) {
        if id == 0 || id != self.last_id {
            self.unread = self.unread.saturating_add(1);
            self.last_id = id;
        }
    }

    /// Whether `cz-mesh` has the connection.
    pub fn held_by_app(&self) -> bool {
        self.holder(Path::new("/proc"))
            .is_some_and(|name| name != "cz-mesh-pipe")
    }

    /// Whether `cz-mesh` or another `cz-mesh-pipe` has the connection.
    pub fn held_by_another(&self) -> bool {
        self.holder_pid != std::process::id() && self.holder(Path::new("/proc")).is_some()
    }

    /// The name of the program that has the connection. A pid of one that was killed can belong
    /// to something else since.
    fn holder(&self, proc: &Path) -> Option<String> {
        let comm = fs::read_to_string(proc.join(self.holder_pid.to_string()).join("comm")).ok()?;
        (self.holder_pid != 0 && comm.starts_with("cz-")).then(|| comm.trim_end().into())
    }
}

/// Whether a program is connected to `port` of this device.
pub fn port_has_client(port: u16) -> bool {
    port_has_client_in(Path::new("/proc"), port)
}

fn port_has_client_in(proc: &Path, port: u16) -> bool {
    const ESTABLISHED: &str = "01";
    let port = format!(":{port:04X}");
    ["net/tcp", "net/tcp6"].iter().any(|table| {
        fs::read_to_string(proc.join(table)).is_ok_and(|table| {
            table.lines().skip(1).any(|line| {
                let mut words = line.split_whitespace().skip(1);
                let local = words.next();
                local.is_some_and(|l| l.ends_with(&port)) && words.nth(1) == Some(ESTABLISHED)
            })
        })
    })
}

/// A text from the mesh, in the form of a line of the history of `cz-mesh`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename = "chat")]
pub struct HeardText {
    pub id: u32,
    pub from: u32,
    pub body: String,
    pub epoch_s: u64,
    pub snr: Option<f32>,
    pub hops: Option<u8>,
}

impl HeardText {
    pub fn of(msg: FromRadioMsg) -> Option<Self> {
        let FromRadioMsg::TextMessage {
            id,
            rx_time,
            from,
            text,
            snr,
            hop_limit,
            hop_start,
            ..
        } = msg
        else {
            return None;
        };
        Some(Self {
            id,
            from,
            body: text,
            epoch_s: match rx_time {
                0 => epoch_now(),
                t => u64::from(t),
            },
            snr: Some(if snr.is_finite() { snr } else { 0.0 }),
            hops: (hop_start > 0).then(|| hop_start.saturating_sub(hop_limit)),
        })
    }
}

fn append_inbox_in_dir(dir: &File, text: &HeardText) -> io::Result<()> {
    let raw = match read_owned_nofollow(&pinned(dir).join(INBOX), MAX_INBOX) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let kept = String::from_utf8_lossy(&raw);
    let line = serde_json::to_string(text)?;
    let mut lines: Vec<&str> = kept
        .lines()
        .filter(|l| !l.is_empty())
        .chain([line.as_str()])
        .collect();
    lines.drain(..lines.len().saturating_sub(INBOX_TEXTS));
    let mut out = lines.join("\n");
    out.push('\n');
    atomic_write_in_dir(dir, INBOX, out.as_bytes())
}

/// Keeps a text for `cz-mesh`. The oldest go when there are too many.
pub fn keep_for_app(dir: &Path, text: &HeardText) -> io::Result<()> {
    with_link_lock(dir, |dir_file| append_inbox_in_dir(dir_file, text))
}

pub fn keep_and_count_for_app(dir: &Path, text: &HeardText) -> io::Result<()> {
    with_link_lock(dir, |dir_file| {
        append_inbox_in_dir(dir_file, text)?;
        LinkStatus::update_in_dir(dir_file, |s| s.count(text.id)).map(drop)
    })
}

fn verify_regular_owned(path: &Path, expected_uid: u32) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
            if !meta.file_type().is_file() {
                return Err(io::Error::new(ErrorKind::InvalidInput, "not a regular file"));
            }
            if meta.uid() != expected_uid {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Stages `INBOX -> INBOX_DRAIN` and unlinks `INBOX_DRAIN` only after `ingest` succeeds.
pub fn drain_kept_with<E>(
    dir: &Path,
    ingest: impl FnOnce(&str) -> Result<(), E>,
) -> io::Result<Result<bool, E>> {
    let uid = euid();
    let staged = with_link_lock(dir, |dir_file| {
        let base = pinned(dir_file);
        let inbox_path = base.join(INBOX);
        let drain_path = base.join(INBOX_DRAIN);
        let drain_meta = verify_regular_owned(&drain_path, uid)?;
        let inbox_meta = verify_regular_owned(&inbox_path, uid)?;

        match (drain_meta.is_some(), inbox_meta.is_some()) {
            (false, false) => return Ok(None),
            (false, true) => {
                fs::rename(&inbox_path, &drain_path)?;
                dir_file.sync_all()?;
            }
            (true, true) => {
                let (prev, _) = read_owned_nofollow_for_uid(&drain_path, MAX_INBOX * 2, uid)?;
                let (next, _) = read_owned_nofollow_for_uid(&inbox_path, MAX_INBOX, uid)?;
                let prev_s = String::from_utf8_lossy(&prev);
                let next_s = String::from_utf8_lossy(&next);
                let mut lines: Vec<&str> = prev_s
                    .lines()
                    .chain(next_s.lines())
                    .filter(|l| !l.is_empty())
                    .collect();
                lines.drain(..lines.len().saturating_sub(INBOX_TEXTS));
                let mut combined = lines.join("\n");
                if !combined.is_empty() {
                    combined.push('\n');
                }
                atomic_write_in_dir(dir_file, INBOX_DRAIN, combined.as_bytes())?;
                fs::remove_file(&inbox_path)?;
                dir_file.sync_all()?;
            }
            (true, false) => {}
        }

        let (raw, ino) = read_owned_nofollow_for_uid(&drain_path, MAX_INBOX * 2, uid)?;
        Ok(Some((String::from_utf8_lossy(&raw).into_owned(), ino)))
    })?;

    let Some((kept, drained_ino)) = staged else {
        return Ok(Ok(false));
    };

    if let Err(err) = ingest(&kept) {
        return Ok(Err(err));
    }

    with_link_lock(dir, |dir_file| {
        let drain_path = pinned(dir_file).join(INBOX_DRAIN);
        if let Some(meta) = verify_regular_owned(&drain_path, uid)? {
            if meta.ino() == drained_ino {
                fs::remove_file(&drain_path)?;
                dir_file.sync_all()?;
            }
        }
        Ok(())
    })?;

    Ok(Ok(true))
}

/// The texts that `cz-mesh-pipe` kept. They are gone from the file after this.
pub fn take_kept(dir: &Path) -> Option<String> {
    let mut out = None;
    match drain_kept_with(dir, |kept| -> Result<(), ()> {
        out = Some(kept.to_owned());
        Ok(())
    }) {
        Ok(Ok(true)) => out,
        _ => None,
    }
}

#[derive(Serialize, Deserialize)]
struct Request {
    id: u32,
    text: String,
}

/// How long one side waits for a line of the other. `cz-mesh` looks at the socket between two
/// messages of the mesh.
const ASK_WAIT: Duration = Duration::from_millis(300);
const ANSWER_WAIT: Duration = Duration::from_secs(4);

fn peer_uid(conn: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `conn` is a valid AF_UNIX socket descriptor and `cred`/`len` match `ucred`.
    let rc = unsafe {
        libc::getsockopt(
            conn.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(cred.uid)
}

fn verify_peer_uid(conn: &UnixStream, expected_uid: u32) -> io::Result<()> {
    if peer_uid(conn)? != expected_uid {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "foreign peer uid",
        ));
    }
    Ok(())
}

fn connect_unix_timeout(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(ErrorKind::InvalidInput.into());
    }
    // SAFETY: zeroed `sockaddr_un` is valid POD.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= addr.sun_path.len() {
        return Err(ErrorKind::InvalidInput.into());
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, &src) in addr.sun_path.iter_mut().zip(bytes.iter()) {
        *dst = src as libc::c_char;
    }

    // SAFETY: valid AF_UNIX stream socket flags; ownership transfers immediately to `stream`.
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a newly created socket fd owned solely here.
    let stream = unsafe { UnixStream::from_raw_fd(raw) };
    let addr_len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    let deadline = Instant::now() + timeout;

    loop {
        // SAFETY: `stream` is valid and `addr` is properly initialized to `addr_len`.
        let rc = unsafe {
            libc::connect(
                stream.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast(),
                addr_len,
            )
        };
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EISCONN) => break,
            Some(libc::EINTR) => continue,
            Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(ErrorKind::TimedOut.into());
                }
                thread::sleep((deadline - now).min(Duration::from_millis(5)));
            }
            Some(code) if code == libc::EINPROGRESS || code == libc::EALREADY => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(ErrorKind::TimedOut.into());
                }
                let wait_ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
                let mut pfd = libc::pollfd {
                    fd: stream.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: `pfd` points to a single valid `pollfd` on stack.
                let prc = unsafe { libc::poll(&mut pfd, 1, wait_ms.max(1)) };
                if prc == 0 {
                    return Err(ErrorKind::TimedOut.into());
                }
                if prc < 0 {
                    let perr = io::Error::last_os_error();
                    if perr.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return Err(perr);
                }
                let mut so_err: libc::c_int = 0;
                let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                // SAFETY: `stream` is a valid socket fd and `so_err`/`len` match `c_int`.
                let grc = unsafe {
                    libc::getsockopt(
                        stream.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_ERROR,
                        (&mut so_err as *mut libc::c_int).cast(),
                        &mut len,
                    )
                };
                if grc != 0 {
                    return Err(io::Error::last_os_error());
                }
                if so_err == 0 {
                    break;
                }
                return Err(io::Error::from_raw_os_error(so_err));
            }
            _ => return Err(err),
        }
    }

    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn write_all_bounded(conn: &UnixStream, mut bytes: &[u8], timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut conn = conn;
    while !bytes.is_empty() {
        if Instant::now() > deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        match conn.write(bytes) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_line(conn: &UnixStream) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    let deadline = Instant::now() + conn.read_timeout()?.unwrap_or(ANSWER_WAIT);
    let mut conn = conn;
    while conn.read(&mut byte)? == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
        if line.len() as u64 > MAX_LINE || Instant::now() > deadline {
            return Err(ErrorKind::InvalidData.into());
        }
    }
    String::from_utf8(line).map_err(|_| ErrorKind::InvalidData.into())
}

/// The way for other programs to send a text on the connection of this one.
pub struct Outbox {
    listener: UnixListener,
    path: PathBuf,
    inode: u64,
}

impl Outbox {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let uid = euid();
        let _ = open_owned_dir_for_uid(dir, uid)?;
        let path = dir.join(OUTBOX);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_socket() => {
                return Err(ErrorKind::AlreadyExists.into())
            }
            Ok(meta) if meta.uid() != uid => return Err(ErrorKind::PermissionDenied.into()),
            // Of an app that was killed, unless somebody answers within CONNECT_WAIT.
            Ok(_) => match connect_unix_timeout(&path, CONNECT_WAIT) {
                Ok(_) => return Err(ErrorKind::AddrInUse.into()),
                Err(e) if e.kind() == ErrorKind::TimedOut => {
                    return Err(ErrorKind::AddrInUse.into())
                }
                Err(_) => fs::remove_file(&path)?,
            },
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let inode = fs::symlink_metadata(&path)?.ino();
        Ok(Self {
            listener,
            path,
            inode,
        })
    }

    /// Hands each waiting text to `send` and passes on its answer.
    pub fn serve(&self, send: &mut dyn FnMut(u32, &str) -> Result<(), String>) {
        self.serve_for_uid(euid(), send);
    }

    fn serve_for_uid(
        &self,
        expected_uid: u32,
        send: &mut dyn FnMut(u32, &str) -> Result<(), String>,
    ) {
        while let Ok((conn, _)) = self.listener.accept() {
            if verify_peer_uid(&conn, expected_uid).is_err() {
                continue;
            }
            let _ = conn.set_read_timeout(Some(ASK_WAIT));
            let _ = conn.set_write_timeout(Some(ASK_WAIT));
            let Ok(line) = read_line(&conn) else {
                continue;
            };
            let sent = match serde_json::from_str::<Request>(&line) {
                Ok(r) if (1..=MAX_TEXT_BYTES).contains(&r.text.len()) => send(r.id, &r.text),
                Ok(r) => Err(format!("text of {} bytes", r.text.len())),
                Err(_) => Err("not a request".into()),
            };
            let answer = match sent {
                Ok(()) => "ok".into(),
                Err(why) => format!("error {}", why.replace('\n', " ")),
            };
            let _ = write_all_bounded(&conn, format!("{answer}\n").as_bytes(), ASK_WAIT);
        }
    }
}

impl Drop for Outbox {
    fn drop(&mut self) {
        // The next worker can have opened its own by now.
        if fs::symlink_metadata(&self.path).is_ok_and(|m| m.ino() == self.inode) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Asks `cz-mesh` to send `text`. `None` when it is not there, so nothing was sent. No answer in
/// time is an error: the text can be on the air already.
fn ask_app(
    dir: &Path,
    id: u32,
    text: &str,
    blocked: &mut dyn FnMut() -> bool,
) -> Option<Result<(), String>> {
    ask_app_for_uid(dir, id, text, euid(), blocked)
}

fn ask_app_for_uid(
    dir: &Path,
    id: u32,
    text: &str,
    expected_uid: u32,
    blocked: &mut dyn FnMut() -> bool,
) -> Option<Result<(), String>> {
    if open_owned_dir_for_uid(dir, expected_uid).is_err() {
        return Some(Err("cz-mesh runtime directory rejected".into()));
    }
    let sock = dir.join(OUTBOX);
    match fs::symlink_metadata(&sock) {
        Ok(meta) => {
            if !meta.file_type().is_socket() || meta.uid() != expected_uid {
                return Some(Err("cz-mesh outbox rejected: invalid socket owner".into()));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return None,
        Err(_) => return None,
    }
    let conn = match connect_unix_timeout(&sock, CONNECT_WAIT) {
        Ok(c) => c,
        Err(e) if e.kind() == ErrorKind::TimedOut => {
            return Some(Err(format!("cz-mesh did not answer: {e}")));
        }
        Err(_) => return None,
    };
    if verify_peer_uid(&conn, expected_uid).is_err() {
        return Some(Err("cz-mesh outbox rejected: foreign peer uid".into()));
    }
    if blocked() {
        return Some(Err("blocked: Passive is on".into()));
    }
    let _ = conn.set_read_timeout(Some(ANSWER_WAIT));
    let _ = conn.set_write_timeout(Some(ASK_WAIT));
    let request = Request {
        id,
        text: text.into(),
    };
    let answer = serde_json::to_string(&request)
        .map_err(io::Error::from)
        .and_then(|line| write_all_bounded(&conn, format!("{line}\n").as_bytes(), ASK_WAIT))
        .and_then(|()| read_line(&conn));
    Some(match answer.as_deref() {
        Ok("ok") => Ok(()),
        Ok(said) => Err(format!("cz-mesh: {}", said.trim_start_matches("error "))),
        Err(e) => Err(format!("cz-mesh did not answer: {e}")),
    })
}

/// Sends `text` through `cz-mesh` when that has the connection. `None` says that the connection
/// is free. `cz-mesh` can be between two connections, so this waits for it up to `patience`.
pub fn send_through_app(
    dir: &Path,
    id: u32,
    text: &str,
    patience: Duration,
) -> Option<Result<(), String>> {
    send_through_app_unless(dir, id, text, patience, crate::passive_enabled)
}

pub fn send_through_app_unless(
    dir: &Path,
    id: u32,
    text: &str,
    patience: Duration,
    mut blocked: impl FnMut() -> bool,
) -> Option<Result<(), String>> {
    let deadline = Instant::now() + patience;
    loop {
        if blocked() {
            return Some(Err("blocked: Passive is on".into()));
        }
        if let Some(answer) = ask_app(dir, id, text, &mut blocked) {
            return Some(answer);
        }
        if !LinkStatus::read(dir).held_by_app() {
            return None;
        }
        if Instant::now() >= deadline {
            return Some(Err("cz-mesh has no connection to meshtasticd".into()));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::proto::{decode_from_radio, sample::from_radio_text};
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("cz-mesh-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }

        fn mode(&self, name: &str) -> u32 {
            fs::symlink_metadata(self.0.join(name)).unwrap().mode() & 0o777
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_status_counts_each_text_once_and_only_its_holder_gives_it_up() {
        let d = Dir::new("status");
        assert_eq!(LinkStatus::read(&d.0), LinkStatus::default());
        LinkStatus::update(&d.0, LinkStatus::release).unwrap();
        assert!(!d.0.join(STATUS).exists(), "nothing to say");

        LinkStatus::update(&d.0, LinkStatus::claim).unwrap();
        for id in [7, 7, 8, 0, 0] {
            LinkStatus::update(&d.0, |s| s.count(id)).unwrap();
        }
        let s = LinkStatus::read(&d.0);
        assert_eq!(
            (s.unread, s.last_id, s.holder_pid),
            (4, 0, std::process::id())
        );
        assert!(s.updated_s > 1_700_000_000);
        assert_eq!(d.mode(STATUS), 0o600);
        assert_eq!(d.mode(LOCK), 0o600);
        let raw = fs::read_to_string(d.0.join(STATUS)).unwrap();
        assert!(
            raw.starts_with(r#"{"unread":4,"last_id":0,"holder_pid":"#),
            "{raw}"
        );

        let s = LinkStatus::update(&d.0, LinkStatus::release).unwrap();
        assert_eq!((s.unread, s.holder_pid), (4, 0));
        let s = LinkStatus::update(&d.0, |s| s.holder_pid = 1).unwrap();
        assert_eq!(LinkStatus::update(&d.0, LinkStatus::release).unwrap(), s);

        fs::write(d.0.join(STATUS), vec![b' '; 1025]).unwrap();
        assert_eq!(LinkStatus::read(&d.0), LinkStatus::default(), "too long");
        LinkStatus::remove(&d.0);
        fs::write(d.0.join("other"), raw).unwrap();
        symlink(d.0.join("other"), d.0.join(STATUS)).unwrap();
        assert_eq!(LinkStatus::read(&d.0), LinkStatus::default(), "a link");
        assert!(LinkStatus::update(&d.0, LinkStatus::claim).is_err());
    }

    #[test]
    fn a_pid_counts_only_while_it_is_the_app() {
        let d = Dir::new("holder");
        let held = |pid: u32| {
            LinkStatus {
                holder_pid: pid,
                ..LinkStatus::default()
            }
            .holder(&d.0)
        };
        for (pid, comm) in [
            (0, "cz-deck"),
            (5, "cz-deck"),
            (6, "cz-mesh-pipe"),
            (7, "bash"),
        ] {
            fs::create_dir(d.0.join(pid.to_string())).unwrap();
            fs::write(d.0.join(pid.to_string()).join("comm"), format!("{comm}\n")).unwrap();
        }
        assert_eq!(held(5).as_deref(), Some("cz-deck"));
        assert_eq!(held(6).as_deref(), Some("cz-mesh-pipe"));
        assert_eq!(
            (held(0), held(7)),
            (None, None),
            "nobody, and a pid that was given again"
        );
        assert_eq!(held(8), None, "ended");
    }

    #[test]
    fn a_client_of_the_port_is_seen_from_the_side_of_the_service() {
        let d = Dir::new("port");
        fs::create_dir(d.0.join("net")).unwrap();
        let seen = |file: &str, local: &str, remote: &str, state: &str| {
            let row = format!("  sl  local_address rem_address st\n 0: {local} {remote} {state} 0\n");
            fs::write(d.0.join("net").join(file), row).unwrap();
            let seen = port_has_client_in(&d.0, 4403);
            fs::remove_file(d.0.join("net").join(file)).unwrap();
            seen
        };
        let (here, there) = ("0100007F:1133", "0100007F:9A5E");
        assert!(!port_has_client_in(&d.0, 4403), "no table");
        assert!(seen("tcp", here, there, "01"));
        assert!(seen(
            "tcp6",
            "00000000000000000000000000000000:1133",
            there,
            "01"
        ));
        assert!(
            !seen("tcp", here, "00000000:0000", "0A"),
            "the service itself"
        );
        assert!(!seen("tcp", here, there, "08"), "a client that is gone");
        assert!(!seen("tcp", there, here, "01"), "the side of the client");
    }

    #[test]
    fn kept_texts_are_taken_once_and_the_newest_stay() {
        let d = Dir::new("inbox");
        assert_eq!(take_kept(&d.0), None);
        let heard = |id| {
            HeardText::of(decode_from_radio(
                &from_radio_text(0x1122_3344, id, 1_798_000_000, &"\u{1}".repeat(230))[4..],
            ))
            .unwrap()
        };
        for id in 1..=70 {
            keep_for_app(&d.0, &heard(id)).unwrap();
        }
        assert_eq!(d.mode(INBOX), 0o600);
        let kept = take_kept(&d.0).unwrap();
        assert_eq!(kept.lines().count(), INBOX_TEXTS);
        assert!(
            kept.starts_with(r#"{"type":"chat","id":7,"from":287454020,"#),
            "{kept}"
        );
        assert_eq!(take_kept(&d.0), None);
    }

    #[test]
    fn atomic_inbox_drain_preserves_failed_batches_and_concurrent_arrivals() {
        let d = Dir::new("atomic-drain");
        let heard = |id: u32, body: &str| HeardText {
            id,
            from: 0x1122_3344,
            body: body.into(),
            epoch_s: 1_798_000_000 + u64::from(id),
            snr: Some(4.0),
            hops: Some(1),
        };

        keep_and_count_for_app(&d.0, &heard(1, "first")).unwrap();
        assert_eq!(LinkStatus::read(&d.0).unread, 1);

        let failed = drain_kept_with(&d.0, |kept| -> Result<(), &'static str> {
            assert!(kept.contains("\"first\""), "{kept}");
            Err("boom")
        })
        .unwrap();
        assert_eq!(failed, Err("boom"));
        assert!(d.0.join(INBOX_DRAIN).exists());
        assert!(!d.0.join(INBOX).exists());

        keep_and_count_for_app(&d.0, &heard(2, "second")).unwrap();
        assert!(d.0.join(INBOX).exists());
        assert_eq!(LinkStatus::read(&d.0).unread, 2);

        let mut seen = String::new();
        let res = drain_kept_with(&d.0, |kept| -> Result<(), &'static str> {
            seen = kept.to_owned();
            keep_and_count_for_app(&d.0, &heard(3, "concurrent")).unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(res, Ok(true));
        assert!(
            seen.contains("\"first\"") && seen.contains("\"second\""),
            "{seen}"
        );
        assert!(!seen.contains("\"concurrent\""), "{seen}");
        assert!(!d.0.join(INBOX_DRAIN).exists(), "drained file unlinked");
        assert!(
            d.0.join(INBOX).exists(),
            "concurrent arrival preserved in fresh inbox"
        );

        let third = take_kept(&d.0).unwrap();
        assert!(third.contains("\"concurrent\""), "{third}");
        assert_eq!(take_kept(&d.0), None);
    }

    #[test]
    fn fstat_uid_peercred_and_connect_timeout_are_enforced() {
        let d = Dir::new("peercred");
        let foreign_uid = euid().wrapping_add(1);

        let file = d.0.join("sample.json");
        fs::write(&file, b"{}\n").unwrap();
        assert!(read_owned_nofollow(&file, 64).is_ok());
        assert_eq!(
            read_owned_nofollow_for_uid(&file, 64, foreign_uid)
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );
        assert_eq!(
            open_owned_dir_for_uid(&d.0, foreign_uid)
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );

        let outbox = Outbox::open(&d.0).unwrap();
        let client = connect_unix_timeout(&d.0.join(OUTBOX), CONNECT_WAIT).unwrap();
        assert!(verify_peer_uid(&client, euid()).is_ok());
        assert_eq!(
            verify_peer_uid(&client, foreign_uid).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        (&client)
            .write_all(b"{\"id\":1,\"text\":\"sneak\"}\n")
            .unwrap();
        let mut invoked = false;
        outbox.serve_for_uid(foreign_uid, &mut |_, _| {
            invoked = true;
            Ok(())
        });
        assert!(!invoked, "foreign peer must not invoke outbox handler");
        drop(client);

        let mut blocked_called = false;
        let refused = ask_app_for_uid(&d.0, 9, "secret", foreign_uid, &mut || {
            blocked_called = true;
            false
        });
        assert!(refused.unwrap().is_err());
        assert!(!blocked_called);
        drop(outbox);

        let sat_path = d.0.join("saturated.sock");
        let bytes = sat_path.as_os_str().as_bytes();
        // SAFETY: zeroed sockaddr_un + valid AF_UNIX bind/listen on owned temp path.
        let listener_fd = unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
            assert!(fd >= 0);
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
            for (dst, &src) in addr.sun_path.iter_mut().zip(bytes.iter()) {
                *dst = src as libc::c_char;
            }
            assert_eq!(
                libc::bind(
                    fd,
                    (&addr as *const libc::sockaddr_un).cast(),
                    std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t
                ),
                0
            );
            assert_eq!(libc::listen(fd, 0), 0);
            fd
        };
        let _listener_guard = unsafe { File::from_raw_fd(listener_fd) };
        let mut fillers = Vec::new();
        for _ in 0..8 {
            match connect_unix_timeout(&sat_path, Duration::from_millis(25)) {
                Ok(c) => fillers.push(c),
                Err(e) => {
                    assert_eq!(e.kind(), ErrorKind::TimedOut);
                    break;
                }
            }
        }
        let start = Instant::now();
        let err = connect_unix_timeout(&sat_path, Duration::from_millis(40)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn texts_go_through_the_open_outbox_and_a_dead_socket_is_replaced() {
        let d = Dir::new("outbox");
        let send = |id, text: &str| send_through_app(&d.0, id, text, Duration::ZERO);
        assert_eq!(send(1, "a"), None, "nobody is there");

        drop(UnixListener::bind(d.0.join(OUTBOX)).unwrap());
        assert_eq!(send(1, "a"), None, "a socket of an app that was killed");

        // A shell with the name of the app: it has the connection, and no socket yet.
        symlink("/bin/sh", d.0.join("cz-deck")).unwrap();
        let mut app = Command::new(d.0.join("cz-deck"))
            .args(["-c", "read x"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        LinkStatus::update(&d.0, |s| s.holder_pid = app.id()).unwrap();
        let busy = send(1, "a");
        app.kill().unwrap();
        app.wait().unwrap();
        assert_eq!(
            busy,
            Some(Err("cz-mesh has no connection to meshtasticd".into()))
        );
        assert_eq!(send(1, "a"), None, "it ended");
        let outbox = Outbox::open(&d.0).unwrap();
        assert_eq!(d.mode(OUTBOX), 0o600);
        assert!(Outbox::open(&d.0).is_err(), "in use");

        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let app = thread::spawn(move || {
            let mut got = Vec::new();
            while !flag.load(Ordering::Relaxed) {
                outbox.serve(&mut |id, text| {
                    got.push((id, text.to_string()));
                    if text == "bad" {
                        return Err("Locked by\nPassive".into());
                    }
                    Ok(())
                });
                thread::sleep(Duration::from_millis(5));
            }
            got
        });
        assert_eq!(send(1, "one \"\n\u{1}"), Some(Ok(())));
        assert_eq!(send(2, "bad"), Some(Err("cz-mesh: Locked by Passive".into())));
        assert_eq!(send(3, &"x".repeat(230)), Some(Ok(())));
        assert_eq!(
            send(4, &"x".repeat(231)),
            Some(Err("cz-mesh: text of 231 bytes".into()))
        );
        assert_eq!(
            send(5, ""),
            Some(Err("cz-mesh: text of 0 bytes".into()))
        );
        let silent = UnixStream::connect(d.0.join(OUTBOX)).unwrap();
        assert_eq!(
            send(6, "after"),
            Some(Ok(())),
            "a client that says nothing is left"
        );
        drop(silent);
        stop.store(true, Ordering::Relaxed);
        let got = app.join().unwrap();
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), [1, 2, 3, 6]);
        assert_eq!(got[0].1, "one \"\n\u{1}");
        assert!(!d.0.join(OUTBOX).exists(), "removed with it");

        let old = Outbox::open(&d.0).unwrap();
        fs::remove_file(d.0.join(OUTBOX)).unwrap();
        let _new = Outbox::open(&d.0).unwrap();
        drop(old);
        assert!(
            d.0.join(OUTBOX).exists(),
            "the socket of the next worker stays"
        );
    }
}
