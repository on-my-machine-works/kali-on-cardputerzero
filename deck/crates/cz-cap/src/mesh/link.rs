//! How `cz-mesh`, `cz-mesh-pipe` and czctl share the one connection that `meshtasticd` serves.
//! A second client would end the connection of the first. In `/run/user/<uid>`:
//!
//! * `cz-mesh-status.json`: who has the connection, or is about to take it, and how many texts
//!   nobody has read. czctl shows that number.
//! * `cz-mesh-outbox.sock`: `cz-mesh` sends what comes in here on its own connection.
//! * `cz-mesh-inbox.jsonl`: the texts that `cz-mesh-pipe` took from the service, for the chat of
//!   `cz-mesh`. The service gives each text to one client only.

use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::proto::FromRadioMsg;
use crate::loot::{atomic_write_private, read_bounded_nofollow};

pub const STATUS: &str = "cz-mesh-status.json";
pub const OUTBOX: &str = "cz-mesh-outbox.sock";
pub const INBOX: &str = "cz-mesh-inbox.jsonl";
/// The most that fits in one packet of the mesh, with room for its header.
pub const MAX_TEXT_BYTES: usize = 230;
/// As many as the chat keeps.
const INBOX_TEXTS: usize = 64;
/// A text of 230 control characters is six times as long in JSON.
const MAX_LINE: u64 = 2048;
const MAX_INBOX: u64 = INBOX_TEXTS as u64 * MAX_LINE;

/// Not `$XDG_RUNTIME_DIR`: czctl gives the apps that it starts another one. Tests set
/// `CZ_RUNTIME_DIR`.
pub fn shared_dir() -> io::Result<PathBuf> {
    // SAFETY: `geteuid` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let dir = std::env::var_os("CZ_RUNTIME_DIR")
        .filter(|s| !s.is_empty())
        .map_or_else(|| PathBuf::from(format!("/run/user/{uid}")), PathBuf::from);
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid {
        return Err(ErrorKind::PermissionDenied.into());
    }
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
    pub fn read(dir: &Path) -> Self {
        read_bounded_nofollow(&dir.join(STATUS), 1024)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    /// Changes the file, if `change` does something.
    pub fn update(dir: &Path, change: impl FnOnce(&mut Self)) -> io::Result<Self> {
        let before = Self::read(dir);
        let mut now = before.clone();
        change(&mut now);
        if now != before {
            now.updated_s = epoch_now();
            atomic_write_private(dir, STATUS, &serde_json::to_vec(&now)?)?;
        }
        Ok(now)
    }

    pub fn remove(dir: &Path) {
        let _ = fs::remove_file(dir.join(STATUS));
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

/// Keeps a text for `cz-mesh`. The oldest go when there are too many.
pub fn keep_for_app(dir: &Path, text: &HeardText) -> io::Result<()> {
    let raw = read_bounded_nofollow(&dir.join(INBOX), MAX_INBOX).unwrap_or_default();
    let kept = String::from_utf8_lossy(&raw);
    let line = serde_json::to_string(text)?;
    let mut lines: Vec<&str> = kept.lines().chain([line.as_str()]).collect();
    lines.drain(..lines.len().saturating_sub(INBOX_TEXTS));
    let mut out = lines.join("\n");
    out.push('\n');
    atomic_write_private(dir, INBOX, out.as_bytes()).map(|_| ())
}

/// The texts that `cz-mesh-pipe` kept. They are gone from the file after this.
pub fn take_kept(dir: &Path) -> Option<String> {
    let path = dir.join(INBOX);
    let raw = match read_bounded_nofollow(&path, MAX_INBOX) {
        Err(e) if e.kind() == ErrorKind::NotFound => return None,
        raw => raw,
    };
    let _ = fs::remove_file(&path);
    raw.ok().map(|b| String::from_utf8_lossy(&b).into_owned())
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
        let path = dir.join(OUTBOX);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_socket() => {
                return Err(ErrorKind::AlreadyExists.into())
            }
            // Of an app that was killed, unless somebody answers.
            Ok(_) if UnixStream::connect(&path).is_ok() => return Err(ErrorKind::AddrInUse.into()),
            Ok(_) => fs::remove_file(&path)?,
            Err(_) => {}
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
        while let Ok((conn, _)) = self.listener.accept() {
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
            let _ = (&conn).write_all(format!("{answer}\n").as_bytes());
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
    let conn = UnixStream::connect(dir.join(OUTBOX)).ok()?;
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
        .and_then(|line| (&conn).write_all(format!("{line}\n").as_bytes()))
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
        assert_eq!((s.unread, s.last_id, s.holder_pid), (4, 0, std::process::id()));
        assert!(s.updated_s > 1_700_000_000);
        assert_eq!(d.mode(STATUS), 0o600);
        let raw = fs::read_to_string(d.0.join(STATUS)).unwrap();
        assert!(raw.starts_with(r#"{"unread":4,"last_id":0,"holder_pid":"#), "{raw}");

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
        for (pid, comm) in [(0, "cz-deck"), (5, "cz-deck"), (6, "cz-mesh-pipe"), (7, "bash")] {
            fs::create_dir(d.0.join(pid.to_string())).unwrap();
            fs::write(d.0.join(pid.to_string()).join("comm"), format!("{comm}\n")).unwrap();
        }
        assert_eq!(held(5).as_deref(), Some("cz-deck"));
        assert_eq!(held(6).as_deref(), Some("cz-mesh-pipe"));
        assert_eq!((held(0), held(7)), (None, None), "nobody, and a pid that was given again");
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
        assert!(seen("tcp6", "00000000000000000000000000000000:1133", there, "01"));
        assert!(!seen("tcp", here, "00000000:0000", "0A"), "the service itself");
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
        assert!(kept.starts_with(r#"{"type":"chat","id":7,"from":287454020,"#), "{kept}");
        assert_eq!(take_kept(&d.0), None);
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
        assert_eq!(busy, Some(Err("cz-mesh has no connection to meshtasticd".into())));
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
        assert_eq!(send(4, &"x".repeat(231)), Some(Err("cz-mesh: text of 231 bytes".into())));
        assert_eq!(send(5, ""), Some(Err("cz-mesh: text of 0 bytes".into())));
        let silent = UnixStream::connect(d.0.join(OUTBOX)).unwrap();
        assert_eq!(send(6, "after"), Some(Ok(())), "a client that says nothing is left");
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
        assert!(d.0.join(OUTBOX).exists(), "the socket of the next worker stays");
    }
}
