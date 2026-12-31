//! Per-session scan snapshots. Resolve storage for every operation so a vault
//! transition cannot leave the app holding an open history or a stale path.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use cz_hub::loot;
use serde::{Deserialize, Serialize};

use crate::scan::Host;

pub const KEEP_PER_CIDR: usize = 20;
const FILE: &str = "netmap.json";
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
    folder: Box<dyn Fn() -> io::Result<PathBuf>>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            folder: Box::new(|| cz_kit::system::captures_dir("netmap")),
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
                .open(&dir)?;
            // Serialize read/modify/rename across instances without a persistent lock file.
            // SAFETY: the directory descriptor stays open through the operation.
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let result = Db::load(dir).and_then(|mut db| f(&mut db));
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

pub struct Db {
    dir: PathBuf,
    scans: Vec<Snapshot>,
}

impl Db {
    fn load(dir: PathBuf) -> io::Result<Self> {
        let scans = read(&dir.join(FILE))?.unwrap_or_default();
        Ok(Self { dir, scans })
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
        loot::atomic_write_private(&self.dir, FILE, &bytes)?;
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
                    Ok(dir.0.to_path_buf())
                }),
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
        Store { folder: Box::new(locked) }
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
        let mut db = Db::load((tmp.store().folder)().unwrap()).unwrap();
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
}
