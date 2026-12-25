//! `/run/user/1000/cz-targets.json`: the cross-app target bus.
//!
//! * MRU ring of at most [`CAP`] deduplicated targets.
//! * Writers take an exclusive `flock` on `cz-targets.json.lock`, write
//!   `.cz-targets.json.tmp.<pid>` and `rename(2)` it over the real file, so a reader
//!   sees either the old or the new file, never half of one. The file lives in
//!   tmpfs, so it costs no SD-card wear and survives the power-fail read-only
//!   remount of the root filesystem.
//! * [`Hub::watch`] notices other apps' writes via inotify (falling back to a
//!   1 s mtime poll) so a target found in cz-jack shows up in cz-lookglass's
//!   picker without a restart.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::target::Target;

/// Ring buffer capacity.
pub const CAP: usize = 32;
pub const FILE_NAME: &str = "cz-targets.json";
/// A write takes a few milliseconds. The shell can freeze an app in the middle of one, and the
/// others must not wait for that app: they write from the thread that draws the screen.
const LOCK_WAIT: Duration = Duration::from_millis(500);

fn default_version() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubFile {
    #[serde(
        default = "default_version",
        rename = "schema_version",
        alias = "version"
    )]
    pub version: u32,
    #[serde(default, deserialize_with = "timestamp")]
    pub updated_at: u64,
    #[serde(default)]
    pub active_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_interface: Option<String>,
    #[serde(default, rename = "targets", alias = "recent_targets")]
    pub recent_targets: Vec<Target>,
}

fn timestamp<'de, D: serde::Deserializer<'de>>(de: D) -> Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Timestamp {
        Seconds(u64),
        Legacy(String),
    }
    Ok(match Timestamp::deserialize(de)? {
        Timestamp::Seconds(n) => n,
        Timestamp::Legacy(s) => crate::time::parse_rfc3339(&s).unwrap_or_default(),
    })
}

impl Default for HubFile {
    fn default() -> Self {
        Self {
            version: 1,
            updated_at: 0,
            active_session: None,
            active_interface: None,
            recent_targets: Vec::new(),
        }
    }
}

impl HubFile {
    /// Insert `targets` at the front (first one ends up most recent), dedup
    /// by kind+value (keeping the newest label/source), cap at [`CAP`].
    pub fn push_front(&mut self, targets: impl IntoIterator<Item = Target>) {
        let now = crate::time::now_unix();
        let old = std::mem::take(&mut self.recent_targets);
        self.recent_targets = targets
            .into_iter()
            .map(|mut t| {
                t.ts = now;
                t
            })
            .chain(old)
            .collect();
        self.normalize();
    }

    pub fn normalize(&mut self) {
        self.version = 1;
        let mut seen = std::collections::HashSet::new();
        self.recent_targets
            .retain(|t| seen.len() < CAP && seen.insert(t.key()));
        for t in &mut self.recent_targets {
            if t.ts == 0 {
                t.ts = self.updated_at;
            }
        }
    }
}

/// Handle on one bus file.
#[derive(Clone, Debug)]
pub struct Hub {
    path: PathBuf,
}

/// `$CZ_HUB_PATH`, else `/run/user/<uid>/cz-targets.json` when that runtime
/// directory exists, else `$XDG_RUNTIME_DIR/cz-targets.json`.
///
/// The login session's `/run/user/<uid>` comes before `$XDG_RUNTIME_DIR`
/// because czctl runs each hosted app under a nested compositor with a private
/// runtime dir (`/run/user/1000/flipctl-app-<pid>-<n>`): following that would
/// give every app its own hub, and nothing would be shared between them.
pub fn default_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CZ_HUB_PATH").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let uid = unsafe { libc::getuid() };
    let session = PathBuf::from(format!("/run/user/{uid}"));
    if session.is_dir() {
        return session.join(FILE_NAME);
    }
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|p| !p.is_empty()) {
        return Path::new(&d).join(FILE_NAME);
    }
    session.join(FILE_NAME)
}

impl Hub {
    pub fn open() -> Self {
        Self {
            path: default_path(),
        }
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn sibling(&self, suffix: &str) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| FILE_NAME.into());
        name.push(suffix);
        self.path.with_file_name(name)
    }

    /// Current contents; a missing or corrupt file reads as empty.
    pub fn read(&self) -> HubFile {
        fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<HubFile>(&b).ok())
            .map(|mut f| {
                f.normalize();
                f
            })
            .unwrap_or_default()
    }

    /// Locked read-modify-write with atomic rename.
    pub fn update(&self, f: impl FnOnce(&mut HubFile)) -> io::Result<HubFile> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.sibling(".lock"))?;
        let asked = Instant::now();
        while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock if asked.elapsed() >= LOCK_WAIT => {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "Hub is busy"));
                }
                io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(2)),
                io::ErrorKind::Interrupted => {}
                _ => return Err(error),
            }
        }
        let mut file = self.read();
        f(&mut file);
        file.normalize();
        file.updated_at = crate::time::now_unix();
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        let tmp = self
            .path
            .with_file_name(format!(".{name}.tmp.{}", std::process::id()));
        let write = || -> io::Result<()> {
            let mut out = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&tmp)?;
            serde_json::to_writer_pretty(&mut out, &file).map_err(io::Error::other)?;
            out.write_all(b"\n")?;
            out.sync_all()?;
            fs::rename(&tmp, &self.path)
        };
        if let Err(error) = write() {
            let _ = fs::remove_file(tmp);
            return Err(error);
        }
        drop(lock); // flock released on close
        Ok(file)
    }

    /// Publish one target as most recent.
    pub fn push(&self, t: Target) -> io::Result<HubFile> {
        self.update(|f| f.push_front([t]))
    }

    /// Publish several (the first becomes most recent).
    pub fn push_many(&self, ts: Vec<Target>) -> io::Result<HubFile> {
        self.update(|f| f.push_front(ts))
    }

    pub fn set_active_interface(&self, iface: &str) -> io::Result<HubFile> {
        let iface = iface.to_string();
        self.update(move |f| f.active_interface = Some(iface))
    }

    /// Call `on_change` (on a helper thread) whenever another writer replaces
    /// the file. Dropping the [`Watcher`] stops it.
    pub fn watch(&self, on_change: impl Fn(HubFile) + Send + 'static) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let hub = self.clone();
        let flag = stop.clone();
        let _ = std::thread::Builder::new()
            .name("cz-hub-watch".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                if !watch_inotify(&hub, &flag, &on_change) {
                    watch_poll(&hub, &flag, &on_change);
                }
            });
        Watcher { stop }
    }
}

/// Stops the watch thread when dropped.
pub struct Watcher {
    stop: Arc<AtomicBool>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn mtime(p: &Path) -> Option<SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn watch_poll(hub: &Hub, stop: &AtomicBool, cb: &dyn Fn(HubFile)) {
    let mut last = mtime(&hub.path);
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1000));
        let now = mtime(&hub.path);
        if now != last {
            last = now;
            cb(hub.read());
        }
    }
}

/// inotify on the parent directory (the file itself is replaced by rename,
/// so a watch on it would go stale after the first write).
fn watch_inotify(hub: &Hub, stop: &AtomicBool, cb: &dyn Fn(HubFile)) -> bool {
    let Some(dir) = hub.path.parent() else {
        return false;
    };
    let _ = fs::create_dir_all(dir);
    let Some(name) = hub.path.file_name().map(|n| n.to_os_string()) else {
        return false;
    };
    let Ok(cdir) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if fd < 0 {
            return false;
        }
        let wd = libc::inotify_add_watch(
            fd,
            cdir.as_ptr(),
            libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_DELETE,
        );
        if wd < 0 {
            libc::close(fd);
            return false;
        }
        let mut buf = [0u8; 4096];
        while !stop.load(Ordering::SeqCst) {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let r = libc::poll(&mut pfd, 1, 500);
            if r <= 0 {
                continue;
            }
            let n = libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len());
            if n <= 0 {
                continue;
            }
            let mut off = 0usize;
            let mut hit = false;
            while off + std::mem::size_of::<libc::inotify_event>() <= n as usize {
                let ev = &*(buf.as_ptr().add(off) as *const libc::inotify_event);
                let name_start = off + std::mem::size_of::<libc::inotify_event>();
                let name_end = name_start + ev.len as usize;
                if ev.len > 0 && name_end <= n as usize {
                    let raw = &buf[name_start..name_end];
                    let raw = &raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())];
                    if raw == name.as_encoded_bytes() {
                        hit = true;
                    }
                }
                off = name_end;
            }
            if hit {
                cb(hub.read());
            }
        }
        libc::close(fd);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::{Kind, Target};

    fn tmp_hub(tag: &str) -> Hub {
        let dir = std::env::temp_dir().join(format!("cz-hub-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Hub::at(dir.join(FILE_NAME))
    }

    #[test]
    fn mru_dedup_and_cap() {
        let hub = tmp_hub("mru");
        assert!(hub.read().recent_targets.is_empty());
        for i in 0..40 {
            hub.push(Target::new(Kind::Ip, format!("10.0.0.{i}"), "test", ""))
                .unwrap();
        }
        let f = hub.read();
        assert_eq!(f.recent_targets.len(), CAP);
        assert_eq!(f.recent_targets[0].value, "10.0.0.39");
        hub.push(Target::new(Kind::Ip, "10.0.0.20", "cz-jack", "Default GW"))
            .unwrap();
        let f = hub.read();
        assert_eq!(f.recent_targets.len(), CAP);
        assert_eq!(f.recent_targets[0].label, "Default GW");
        assert_eq!(
            f.recent_targets
                .iter()
                .filter(|t| t.value == "10.0.0.20")
                .count(),
            1
        );
        let name = hub.path.file_name().unwrap().to_string_lossy();
        let tmp = hub
            .path
            .with_file_name(format!(".{name}.tmp.{}", std::process::id()));
        assert!(!tmp.exists(), "tmp file must be renamed away");
        assert_eq!(f.version, 1);
        assert!(f.updated_at > 0);
    }

    #[test]
    fn a_file_of_every_kind_round_trips() {
        let hub = tmp_hub("example");
        let example = r#"{
          "version": 1,
          "updated_at": "2026-12-03T15:30:00Z",
          "active_interface": "eth0",
          "recent_targets": [
            { "kind": "cidr", "value": "10.0.20.0/24", "source": "cz-jack", "label": "VLAN 20 Corp" },
            { "kind": "ip",   "value": "10.0.20.1",    "source": "cz-jack", "label": "Default GW" },
            { "kind": "fqdn", "value": "intranet.lan", "source": "cz-pktlens", "label": "mDNS/DNS" }
          ]
        }"#;
        fs::write(hub.path(), example).unwrap();
        let f = hub.read();
        assert_eq!(f.active_interface.as_deref(), Some("eth0"));
        assert_eq!(f.recent_targets.len(), 3);
        assert_eq!(f.recent_targets[2].kind, Kind::Fqdn);
        hub.push_many(vec![
            Target::new(Kind::Fqdn, "api.example.com", "cz-lookglass", ""),
            Target::new(Kind::Cidr, "10.0.20.0/24", "cz-netmap", "rescan"),
        ])
        .unwrap();
        let f = hub.read();
        let vals: Vec<&str> = f.recent_targets.iter().map(|t| t.value.as_str()).collect();
        assert_eq!(
            vals,
            [
                "api.example.com",
                "10.0.20.0/24",
                "10.0.20.1",
                "intranet.lan"
            ]
        );
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(hub.path()).unwrap()).unwrap();
        assert_eq!(raw["schema_version"], 1);
        assert_eq!(raw["targets"][1]["kind"], "cidr");
        assert_eq!(raw["targets"][2]["kind"], "host");
        assert_eq!(raw["targets"][2]["ts"], 1_796_311_800u64);
        assert_eq!(raw["targets"][2]["meta"], "Default GW");
        assert_eq!(raw["targets"][2]["src"], "cz-jack");
    }

    #[test]
    fn corrupt_file_reads_empty() {
        let hub = tmp_hub("corrupt");
        fs::write(hub.path(), "{not json").unwrap();
        assert_eq!(hub.read(), HubFile::default());
        hub.push(Target::new(Kind::Fqdn, "intranet.lan", "t", ""))
            .unwrap();
        assert_eq!(hub.read().recent_targets.len(), 1);
    }

    #[test]
    fn concurrent_writers_lose_nothing() {
        let hub = tmp_hub("conc");
        let handles: Vec<_> = (0..4)
            .map(|w| {
                let hub = hub.clone();
                std::thread::spawn(move || {
                    for i in 0..6 {
                        hub.push(Target::new(Kind::Ip, format!("10.{w}.0.{i}"), "t", ""))
                            .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(hub.read().recent_targets.len(), 24);
    }

    #[test]
    fn a_lock_that_stays_does_not_hold_the_writer() {
        let hub = tmp_hub("stuck");
        let held = fs::File::create(hub.sibling(".lock")).unwrap();
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
        let asked = Instant::now();
        let error = hub
            .push(Target::new(Kind::Ip, "10.0.0.1", "t", ""))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(asked.elapsed() < Duration::from_secs(5));
        drop(held);
        hub.push(Target::new(Kind::Ip, "10.0.0.1", "t", ""))
            .unwrap();
    }

    #[test]
    fn watcher_sees_other_writers() {
        let hub = tmp_hub("watch");
        let (tx, rx) = std::sync::mpsc::channel();
        let _w = hub.watch(move |f| {
            let _ = tx.send(f);
        });
        std::thread::sleep(Duration::from_millis(100));
        Hub::at(hub.path())
            .push(Target::new(
                Kind::Cidr,
                "10.0.20.0/24",
                "cz-jack",
                "VLAN 20",
            ))
            .unwrap();
        let f = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("watch event");
        assert_eq!(f.recent_targets[0].value, "10.0.20.0/24");
    }
}
