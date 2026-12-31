//! Per-session scan snapshots. Resolve storage for every operation so a vault
//! transition cannot leave the app holding an open history or a stale path.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use cz_hub::loot::{self, LootDir, StorageMode};
use serde::{Deserialize, Serialize};

use crate::scan::Host;

pub const KEEP_PER_CIDR: usize = 20;
const FILE: &str = "netmap.json";
const RAM: &str = "pending.json";
const MAX_BYTES: u64 = 16 << 20;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanMeta {
    pub id: i64,
    pub cidr: String,
    pub preset: String,
    pub timestamp: u64,
    pub command: String,
    pub hosts_up: usize,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    meta: ScanMeta,
    hosts: Vec<Host>,
}

pub struct Store {
    folder: Box<dyn Fn() -> io::Result<LootDir>>,
    old: Option<PathBuf>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            folder: Box::new(|| loot::resolve("netmap")),
            old: Some(cz_kit::system::home().join(".local/share/cz-deck/netmap.db")),
        }
    }
}

impl Store {
    pub fn with<R>(&self, f: impl FnOnce(&mut Db) -> io::Result<R>) -> Result<R, String> {
        let run = || {
            let dir = (self.folder)()?;
            let lock = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
                .open(&dir.path)?;
            // Serialize read/modify/rename across instances without a persistent lock file.
            // SAFETY: the directory descriptor stays open through the operation.
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let result = Db::load(dir, self.old.as_deref()).and_then(|mut db| f(&mut db));
            // Release explicitly: a concurrent fork can hold the same open
            // description until exec, even with close-on-exec set.
            // SAFETY: lock still owns the descriptor.
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
            result
        };
        run().map_err(|e| e.to_string())
    }
}

fn read(path: &Path) -> io::Result<Option<Vec<Snapshot>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let info = file.metadata()?;
    if !info.is_file() || info.nlink() != 1 || info.len() > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if info.mode() & 0o7777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    let mut data = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(serde_json::from_slice(&data)?))
}

fn legacy(path: &Path) -> io::Result<Vec<Snapshot>> {
    let out = Command::new("/usr/bin/timeout")
        .args(["-s", "KILL", "3", "/usr/bin/python3", "-I", "-c", include_str!("legacy.py")])
        .arg(path)
        .arg(MAX_BYTES.to_string())
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other("legacy import unavailable"));
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

pub struct Db {
    dir: LootDir,
    scans: Vec<Snapshot>,
}

impl Db {
    fn filename(&self) -> &'static str {
        if self.dir.mode == StorageMode::TmpfsFallback {
            RAM
        } else {
            FILE
        }
    }

    fn load(dir: LootDir, old: Option<&Path>) -> io::Result<Self> {
        let mut db = Self { dir, scans: Vec::new() };
        let current = read(&db.dir.path.join(db.filename()))?;
        let initialized = current.is_some();
        db.scans = current.unwrap_or_default();
        if db.dir.mode == StorageMode::TmpfsFallback {
            return Ok(db);
        }
        let mut changed = false;
        if !initialized {
            let local = db.dir.path.join("netmap.db");
            let old = old.filter(|_| cz_hub::session::active_session().is_none());
            for source in std::iter::once(local.as_path()).chain(old) {
                if !source.symlink_metadata().is_ok_and(|m| m.is_file()) {
                    continue;
                }
                match legacy(source) {
                    Ok(scans) => {
                        db.merge(scans)?;
                        changed = true;
                    }
                    Err(e) => eprintln!("cz-netmap: {} stays: {e}", source.display()),
                }
            }
        }

        // Vault adoption gives collisions numbered names. Merge before removing
        // any pending file, and tolerate a crash between those two operations.
        let mut pending = Vec::new();
        for entry in fs::read_dir(&db.dir.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == RAM
                || name
                    .strip_prefix("pending-")
                    .and_then(|s| s.strip_suffix(".json"))
                    .is_some_and(|n| n.parse::<u32>().is_ok())
            {
                pending.push(entry.path());
            }
        }
        pending.sort();
        for path in &pending {
            if let Some(scans) = read(path)? {
                db.merge(scans)?;
                changed = true;
            }
        }
        if changed {
            db.write()?;
            for path in pending {
                fs::remove_file(path)?;
            }
        }
        Ok(db)
    }

    fn merge(&mut self, mut scans: Vec<Snapshot>) -> io::Result<()> {
        if self.scans.is_empty() {
            self.scans = scans;
            return Ok(());
        }
        // Pending files are newest first. Reassign IDs in original insertion
        // order so a pair of scans in the same second stays in the same order.
        scans.sort_by_key(|s| s.meta.id);
        let mut id = self.next_id()?;
        for mut s in scans {
            if self.scans.iter().any(|known| {
                let (a, b) = (&known.meta, &s.meta);
                a.timestamp == b.timestamp
                    && a.cidr == b.cidr
                    && a.preset == b.preset
                    && a.command == b.command
                    && known.hosts == s.hosts
            }) {
                continue;
            }
            s.meta.id = id;
            id = id.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
            self.scans.push(s);
        }
        Ok(())
    }

    fn next_id(&self) -> io::Result<i64> {
        self.scans
            .iter()
            .map(|s| s.meta.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(io::ErrorKind::InvalidData.into())
    }

    fn write(&mut self) -> io::Result<()> {
        self.scans.sort_by_key(|s| std::cmp::Reverse((s.meta.timestamp, s.meta.id)));
        let mut counts = BTreeMap::new();
        self.scans.retain(|s| {
            let count = counts.entry(s.meta.cidr.clone()).or_insert(0);
            *count += 1;
            *count <= KEEP_PER_CIDR
        });
        let bytes = serde_json::to_vec(&self.scans)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::other("history too large"));
        }
        loot::atomic_write_private(&self.dir.path, self.filename(), &bytes)?;
        Ok(())
    }

    pub fn save_scan(
        &mut self,
        cidr: &str,
        preset: &str,
        timestamp: u64,
        command: &str,
        hosts: &[Host],
    ) -> io::Result<i64> {
        let id = self.next_id()?;
        let meta = ScanMeta {
            id,
            cidr: cidr.into(),
            preset: preset.into(),
            timestamp,
            command: command.into(),
            hosts_up: hosts.len(),
        };
        self.scans.push(Snapshot { meta, hosts: hosts.to_vec() });
        self.write()?;
        Ok(id)
    }

    pub fn history(&self, cidr: &str) -> io::Result<Vec<ScanMeta>> {
        Ok(self.scans.iter().filter(|s| s.meta.cidr == cidr).map(|s| s.meta.clone()).collect())
    }

    pub fn previous(&self, cidr: &str, before: Option<i64>) -> io::Result<Option<ScanMeta>> {
        let mut scans = self.history(cidr)?.into_iter();
        if let Some(b) = before {
            scans.find(|m| m.id == b);
        }
        Ok(scans.next())
    }

    pub fn baseline(
        &self,
        cidr: &str,
        before: Option<i64>,
    ) -> io::Result<(Option<ScanMeta>, Vec<Host>)> {
        let base = self.previous(cidr, before)?;
        let hosts = base.as_ref().map(|b| self.hosts(b.id)).transpose()?.unwrap_or_default();
        Ok((base, hosts))
    }

    pub fn hosts(&self, scan_id: i64) -> io::Result<Vec<Host>> {
        let mut hosts = self
            .scans
            .iter()
            .find(|s| s.meta.id == scan_id)
            .map(|s| s.hosts.clone())
            .unwrap_or_default();
        hosts.sort_by_key(Host::ip_key);
        Ok(hosts)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::scan::parse_document;
    use cz_runner::fixture::read_fixture;
    use std::sync::atomic::{AtomicU32, Ordering};

    const NET: &str = "10.0.20.0/24";

    /// A folder that goes with the last value that holds it.
    #[derive(Clone)]
    struct Temp(std::rc::Rc<PathBuf>);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!(
                "cz-netmap-db-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let dir = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.into())
        }

        fn store(&self) -> Store {
            let dir = self.clone();
            Store {
                folder: Box::new(move || {
                    loot::ensure_private_dir(&dir.0)?;
                    Ok(LootDir { path: dir.0.to_path_buf(), mode: StorageMode::Local })
                }),
                old: Some(self.0.join("old/netmap.db")),
            }
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            if std::rc::Rc::strong_count(&self.0) == 1 {
                let _ = std::fs::remove_dir_all(&*self.0);
            }
        }
    }

    pub fn temp_store() -> Store {
        Temp::new().store()
    }

    pub fn locked_store() -> Store {
        let locked = || Err(io::Error::new(io::ErrorKind::PermissionDenied, cz_hub::vault::LOCKED));
        Store { folder: Box::new(locked), old: None }
    }

    fn scan_of(name: &str) -> Vec<Host> {
        parse_document(&read_fixture(&format!("netmap/{name}")).unwrap()).0
    }

    fn times(d: &mut Db) -> io::Result<Vec<u64>> {
        Ok(d.history(NET)?.iter().map(|m| m.timestamp).collect())
    }

    #[test]
    fn nothing_is_open_or_left_over_between_operations() {
        let tmp = Temp::new();
        let store = tmp.store();
        store
            .with(|d| d.save_scan(NET, "F", 100, "nmap -F", &scan_of("nmap_F_10.0.20.0_24.xml")))
            .unwrap();
        assert_eq!(store.with(times).unwrap(), [100]);
        let files: Vec<_> =
            std::fs::read_dir(&*tmp.0).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(files, [FILE]);
        assert_eq!(fs::metadata(&*tmp.0).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(tmp.0.join(FILE)).unwrap().mode() & 0o777, 0o600);
        let held = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .filter_map(|f| std::fs::read_link(f.path()).ok());
        assert_eq!(held.filter(|p| p.starts_with(&*tmp.0)).count(), 0);
    }

    #[test]
    fn round_trip_history_and_prune() {
        let tmp = Temp::new();
        let mut db = Db::load((tmp.store().folder)().unwrap(), None).unwrap();
        let (prev, _) =
            parse_document(&read_fixture("netmap/nmap_F_10.0.20.0_24_prev.xml").unwrap());
        let (cur, _) = parse_document(&read_fixture("netmap/nmap_F_10.0.20.0_24.xml").unwrap());
        let a = db.save_scan("10.0.20.0/24", "F", 100, "nmap -F", &prev).unwrap();
        let b = db.save_scan("10.0.20.0/24", "F", 200, "nmap -F", &cur).unwrap();
        db.save_scan("10.0.30.0/24", "sn", 150, "nmap -sn", &[]).unwrap();
        let h = db.history("10.0.20.0/24").unwrap();
        assert_eq!(h.iter().map(|m| m.id).collect::<Vec<_>>(), vec![b, a]);
        assert_eq!(db.previous("10.0.20.0/24", Some(b)).unwrap().unwrap().id, a);
        assert_eq!(db.previous("10.0.20.0/24", None).unwrap().unwrap().id, b);
        let back = db.hosts(a).unwrap();
        assert_eq!(back.len(), prev.len());
        assert_eq!(back[0].ports, prev[0].ports);
        for i in 0..KEEP_PER_CIDR + 5 {
            db.save_scan("10.0.20.0/24", "F", 300 + i as u64, "nmap -F", &cur).unwrap();
        }
        assert_eq!(db.history("10.0.20.0/24").unwrap().len(), KEEP_PER_CIDR);
        assert!(db.hosts(a).unwrap().is_empty(), "pruned scans drop their hosts");
        assert_eq!(tmp.store().with(|d| d.history("10.0.30.0/24")).unwrap().len(), 1);
    }

    #[test]
    fn malformed_or_linked_history_is_never_overwritten() {
        use std::os::unix::fs::symlink;
        let tmp = Temp::new();
        let store = tmp.store();
        let old = tmp.0.join("netmap.db");
        fs::write(&old, b"not a database").unwrap();
        assert!(store.with(times).unwrap().is_empty());
        let path = tmp.0.join(FILE);
        symlink(&old, &path).unwrap();
        assert!(store.with(times).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"not a database");
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"{").unwrap();
        assert!(store.with(|d| d.save_scan(NET, "F", 1, "", &[])).is_err());
        assert_eq!(fs::read(path).unwrap(), b"{");
    }

    #[test]
    fn imports_both_legacy_locations_once_including_uncheckpointed_wal() {
        let tmp = Temp::new();
        let store = tmp.store();
        let old = store.old.as_ref().unwrap();
        fs::create_dir(old.parent().unwrap()).unwrap();
        let local = tmp.0.join("netmap.db");
        let status = Command::new("/usr/bin/python3").args(["-I", "-c", r#"
import os, sqlite3, sys
for ts, path in enumerate(sys.argv[1:], 1):
    db = sqlite3.connect(path)
    if ts == 2:
        db.execute("PRAGMA journal_mode=WAL")
    db.executescript("""
        CREATE TABLE scans(id INTEGER PRIMARY KEY, network_cidr, preset, timestamp, command, hosts_up);
        CREATE TABLE hosts(scan_id, host_ip, mac, vendor, hostname, open_ports_json);
        INSERT INTO hosts VALUES(1,'10.0.20.3','','','host','[{"port":443,"proto":"tcp"}]');
    """)
    db.execute("INSERT INTO scans VALUES(1, '10.0.20.0/24','F',?,'nmap -F',1)", (ts,))
    db.commit()
os._exit(0)
"#]).arg(&local).arg(old).status().unwrap();
        assert!(status.success());
        let wal = old.with_extension("db-wal");
        let before = [&local, old, &wal].map(|p| fs::read(p).unwrap());
        assert_eq!(store.with(times).unwrap(), [2, 1]);
        let (_, hosts) = store.with(|d| d.baseline(NET, None)).unwrap();
        assert_eq!(hosts[0].ports[0].port, 443);
        assert_eq!(before, [&local, old, &wal].map(|p| fs::read(p).unwrap()));
        fs::write(old, "changed").unwrap();
        assert_eq!(store.with(times).unwrap(), [2, 1]);
    }

    #[test]
    fn locked_scans_are_isolated_and_merge_after_vault_adoption() {
        let disk = Temp::new();
        let ram = Temp::new();
        let store = disk.store();
        store.with(|d| d.save_scan(NET, "F", 1, "", &[])).unwrap();
        let pending = Store {
            folder: Box::new({
                let dir = ram.0.clone();
                move || Ok(LootDir { path: dir.to_path_buf(), mode: StorageMode::TmpfsFallback })
            }),
            old: None,
        };
        assert!(pending.with(times).unwrap().is_empty());
        pending.with(|d| d.save_scan(NET, "F", 2, "", &[])).unwrap();
        pending.with(|d| d.save_scan(NET, "sn", 2, "", &[])).unwrap();
        assert_eq!(pending.with(times).unwrap(), [2, 2]);
        assert_eq!(store.with(times).unwrap(), [1]);
        for name in [RAM, "pending-1.json"] {
            fs::copy(ram.0.join(RAM), disk.0.join(name)).unwrap();
        }
        assert_eq!(store.with(times).unwrap(), [2, 2, 1]);
        assert_eq!(store.with(|d| d.history(NET)).unwrap()[0].preset, "sn");
        assert!(!disk.0.join(RAM).exists());
        assert!(!disk.0.join("pending-1.json").exists());
    }
}
