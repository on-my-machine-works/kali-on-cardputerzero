//! Scan history in `~/captures/netmap/netmap.db`.
//!
//! One `hosts` row per host per scan: (network_cidr, scan_id, timestamp,
//! host_ip, mac, vendor, hostname, open_ports_json), plus a `scans` row with
//! the preset and command so diffs know whether ports were probed.

use std::io;
use std::path::{Path, PathBuf};

use cz_hub::store::{self, rusqlite};
use rusqlite::{params, Connection, Transaction};

use crate::scan::{Host, Port};

const MIGRATIONS: &[&str] = &["CREATE TABLE scans (
        id INTEGER PRIMARY KEY,
        network_cidr TEXT NOT NULL,
        preset TEXT NOT NULL,
        timestamp INTEGER NOT NULL,
        command TEXT NOT NULL,
        hosts_up INTEGER NOT NULL
     );
     CREATE TABLE hosts (
        network_cidr TEXT NOT NULL,
        scan_id INTEGER NOT NULL REFERENCES scans(id) ON DELETE CASCADE,
        timestamp INTEGER NOT NULL,
        host_ip TEXT NOT NULL,
        mac TEXT NOT NULL,
        vendor TEXT NOT NULL,
        hostname TEXT NOT NULL,
        open_ports_json TEXT NOT NULL
     );
     CREATE INDEX scans_by_cidr ON scans(network_cidr, timestamp);
     CREATE INDEX hosts_by_scan ON hosts(scan_id)"];

/// Snapshots kept per CIDR; older ones are pruned (SD card space).
pub const KEEP_PER_CIDR: i64 = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanMeta {
    pub id: i64,
    pub cidr: String,
    pub preset: String,
    pub timestamp: u64,
    pub command: String,
    pub hosts_up: usize,
}

impl ScanMeta {
    /// Whether this scan looked at ports (a `-sn` sweep did not).
    pub fn probed_ports(&self) -> bool {
        self.preset != "sn"
    }
}

/// Opens the history for one operation at a time: a file held open by an idle
/// app would make the storage vault close the app to lock.
pub struct Store {
    folder: Box<dyn Fn() -> io::Result<PathBuf>>,
    /// Where the history was kept before it moved to `~/captures`.
    old: PathBuf,
}

impl Default for Store {
    fn default() -> Self {
        Self::new(
            || cz_kit::system::captures_dir("netmap"),
            cz_kit::system::home().join(".local/share/cz-deck/netmap.db"),
        )
    }
}

impl Store {
    pub fn new(folder: impl Fn() -> io::Result<PathBuf> + 'static, old: PathBuf) -> Self {
        Self { folder: Box::new(folder), old }
    }

    /// Run `f` on the open history. The error is ready for `save_error`.
    pub fn with<R>(&self, f: impl FnOnce(&mut Db) -> rusqlite::Result<R>) -> Result<R, String> {
        let path = (self.folder)().map_err(|e| e.to_string())?.join("netmap.db");
        let mut db = Db::open(&path).map_err(|e| e.to_string())?;
        if self.old.exists() {
            if let Err(e) = adopt(&mut db, &self.old) {
                eprintln!("cz-netmap: {} stays: {e}", self.old.display());
            }
        }
        f(&mut db).map_err(|e| e.to_string())
    }

    /// Move a history from before `~/captures` now, not at the first scan.
    pub fn adopt_old(&self) {
        if self.old.exists() {
            if let Err(e) = self.with(|_| Ok(())) {
                eprintln!("cz-netmap: {} stays: {e}", self.old.display());
            }
        }
    }
}

/// Copy the scans of `old` into `db`, read them back, then remove `old`.
fn adopt(db: &mut Db, old: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let from = Db::open(old)?;
    let scans = from.scans()?;
    let tx = db.conn.transaction()?;
    for s in &scans {
        if find(&tx, s)?.is_none() {
            insert(&tx, &s.cidr, &s.preset, s.timestamp, &s.command, &from.hosts(s.id)?)?;
        }
    }
    tx.commit()?;
    for s in &scans {
        let copied = match find(&db.conn, s)? {
            Some(id) => db.hosts(id)? == from.hosts(s.id)?,
            None => db.history(&s.cidr)?.len() as i64 == KEEP_PER_CIDR,
        };
        if !copied {
            return Err(format!("the copy of scan {} does not match", s.id).into());
        }
    }
    drop(from);
    std::fs::remove_file(old)?;
    if let Some(dir) = old.parent() {
        std::fs::File::open(dir)?.sync_all()?;
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

fn find(conn: &Connection, s: &ScanMeta) -> rusqlite::Result<Option<i64>> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        "SELECT id FROM scans WHERE network_cidr = ?1 AND timestamp = ?2 AND preset = ?3 AND command = ?4",
        params![s.cidr, s.timestamp as i64, s.preset, s.command],
        |r| r.get(0),
    )
    .optional()
}

fn insert(tx: &Transaction, cidr: &str, preset: &str, ts: u64, command: &str, hosts: &[Host]) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO scans(network_cidr, preset, timestamp, command, hosts_up) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![cidr, preset, ts as i64, command, hosts.len() as i64],
    )?;
    let id = tx.last_insert_rowid();
    let mut st = tx.prepare(
        "INSERT INTO hosts(network_cidr, scan_id, timestamp, host_ip, mac, vendor, hostname, open_ports_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for h in hosts {
        let ports = serde_json::to_string(&h.ports).unwrap_or_else(|_| "[]".into());
        st.execute(params![cidr, id, ts as i64, h.ip, h.mac, h.vendor, h.hostname, ports])?;
    }
    tx.execute(
        "DELETE FROM scans WHERE network_cidr = ?1 AND id NOT IN
           (SELECT id FROM scans WHERE network_cidr = ?1 ORDER BY timestamp DESC, id DESC LIMIT ?2)",
        params![cidr, KEEP_PER_CIDR],
    )?;
    Ok(id)
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::init(store::open_at(path)?)
    }

    fn init(conn: Connection) -> rusqlite::Result<Self> {
        store::migrate(&conn, MIGRATIONS)?;
        Ok(Self { conn })
    }

    pub fn save_scan(&mut self, cidr: &str, preset: &str, ts: u64, command: &str, hosts: &[Host]) -> rusqlite::Result<i64> {
        let tx = self.conn.transaction()?;
        let id = insert(&tx, cidr, preset, ts, command, hosts)?;
        tx.commit()?;
        Ok(id)
    }

    fn meta(row: &rusqlite::Row) -> rusqlite::Result<ScanMeta> {
        Ok(ScanMeta {
            id: row.get(0)?,
            cidr: row.get(1)?,
            preset: row.get(2)?,
            timestamp: row.get::<_, i64>(3)? as u64,
            command: row.get(4)?,
            hosts_up: row.get::<_, i64>(5)? as usize,
        })
    }

    fn scans(&self) -> rusqlite::Result<Vec<ScanMeta>> {
        let mut st = self.conn.prepare(
            "SELECT id, network_cidr, preset, timestamp, command, hosts_up FROM scans ORDER BY timestamp, id",
        )?;
        let rows = st.query_map([], Self::meta)?;
        rows.collect()
    }

    /// Snapshots of `cidr`, newest first.
    pub fn history(&self, cidr: &str) -> rusqlite::Result<Vec<ScanMeta>> {
        let mut st = self.conn.prepare(
            "SELECT id, network_cidr, preset, timestamp, command, hosts_up FROM scans
             WHERE network_cidr = ?1 ORDER BY timestamp DESC, id DESC",
        )?;
        let rows = st.query_map(params![cidr], Self::meta)?;
        rows.collect()
    }

    /// The newest snapshot of `cidr` taken before scan `before` (or the newest at all).
    pub fn previous(&self, cidr: &str, before: Option<i64>) -> rusqlite::Result<Option<ScanMeta>> {
        let mut scans = self.history(cidr)?.into_iter();
        if let Some(b) = before {
            scans.find(|m| m.id == b);
        }
        Ok(scans.next())
    }

    /// [`Self::previous`] with its hosts.
    pub fn baseline(&self, cidr: &str, before: Option<i64>) -> rusqlite::Result<(Option<ScanMeta>, Vec<Host>)> {
        let base = self.previous(cidr, before)?;
        let hosts = base.as_ref().map(|b| self.hosts(b.id)).transpose()?.unwrap_or_default();
        Ok((base, hosts))
    }

    pub fn hosts(&self, scan_id: i64) -> rusqlite::Result<Vec<Host>> {
        let mut st = self
            .conn
            .prepare("SELECT host_ip, mac, vendor, hostname, open_ports_json FROM hosts WHERE scan_id = ?1")?;
        let rows = st.query_map(params![scan_id], |r| {
            let ports: String = r.get(4)?;
            Ok(Host {
                ip: r.get(0)?,
                mac: r.get(1)?,
                vendor: r.get(2)?,
                hostname: r.get(3)?,
                ports: serde_json::from_str::<Vec<Port>>(&ports).unwrap_or_default(),
            })
        })?;
        let mut v: Vec<Host> = rows.collect::<rusqlite::Result<_>>()?;
        v.sort_by_key(Host::ip_key);
        Ok(v)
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
            let name = format!("cz-netmap-db-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let dir = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.into())
        }

        fn store(&self) -> Store {
            let dir = self.clone();
            Store::new(move || Ok(dir.0.to_path_buf()), self.0.join("old/netmap.db"))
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
        Store::new(locked, PathBuf::from("/nonexistent"))
    }

    fn scan_of(name: &str) -> Vec<Host> {
        parse_document(&read_fixture(&format!("netmap/{name}")).unwrap()).0
    }

    /// The old place, as the released app left it: WAL mode, perhaps not closed.
    fn old_history(tmp: &Temp, scans: &[(&str, u64, &[Host])]) -> (PathBuf, Db) {
        let old = tmp.0.join("old/netmap.db");
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        let mut db = Db::open(&old).unwrap();
        db.conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        for (cidr, ts, hosts) in scans {
            db.save_scan(cidr, "F", *ts, "nmap -F", hosts).unwrap();
        }
        (old, db)
    }

    fn times(d: &mut Db) -> rusqlite::Result<Vec<u64>> {
        Ok(d.history(NET)?.iter().map(|m| m.timestamp).collect())
    }

    #[test]
    fn nothing_is_open_or_left_over_between_operations() {
        let tmp = Temp::new();
        let store = tmp.store();
        store.with(|d| d.save_scan(NET, "F", 100, "nmap -F", &scan_of("nmap_F_10.0.20.0_24.xml"))).unwrap();
        assert_eq!(store.with(times).unwrap(), [100]);
        let files: Vec<_> = std::fs::read_dir(&*tmp.0).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(files, ["netmap.db"]);
        let held = std::fs::read_dir("/proc/self/fd").unwrap().flatten().filter_map(|f| std::fs::read_link(f.path()).ok());
        assert_eq!(held.filter(|p| p.starts_with(&*tmp.0)).count(), 0);
    }

    #[test]
    fn an_old_history_moves_with_its_wal() {
        let tmp = Temp::new();
        let hosts = scan_of("nmap_F_10.0.20.0_24.xml");
        let (old, db) = old_history(&tmp, &[(NET, 100, &hosts), (NET, 200, &[])]);
        assert!(std::fs::metadata(old.with_extension("db-wal")).unwrap().len() > 0);
        // As after a crash: the main file does not have the scans yet.
        std::mem::forget(db);
        let copy = tmp.0.join("copy");
        std::fs::rename(old.parent().unwrap(), &copy).unwrap();
        std::fs::create_dir(old.parent().unwrap()).unwrap();
        for name in ["netmap.db", "netmap.db-wal"] {
            std::fs::copy(copy.join(name), old.with_file_name(name)).unwrap();
        }

        let store = tmp.store();
        store.adopt_old();
        assert!(!old.parent().unwrap().exists());
        assert_eq!(store.with(times).unwrap(), [200, 100]);
        let (base, back) = store.with(|d| d.baseline(NET, d.history(NET)?.first().map(|m| m.id))).unwrap();
        assert_eq!(base.unwrap().timestamp, 100);
        assert_eq!(back.len(), hosts.len());
    }

    #[test]
    fn an_old_history_joins_a_new_one_once() {
        let tmp = Temp::new();
        let store = tmp.store();
        store.with(|d| d.save_scan(NET, "F", 300, "nmap -F", &[])).unwrap();
        for _ in 0..2 {
            drop(old_history(&tmp, &[(NET, 100, &[]), ("10.0.30.0/24", 150, &[])]));
            store.adopt_old();
        }
        assert_eq!(store.with(times).unwrap(), [300, 100]);
        // An older scan that arrives later is still the one before.
        let before = store.with(|d| d.previous(NET, d.history(NET)?.first().map(|m| m.id))).unwrap();
        assert_eq!(before.unwrap().timestamp, 100);
        assert_eq!(store.with(|d| d.history("10.0.30.0/24")).unwrap().len(), 1);
    }

    #[test]
    fn an_old_history_stays_when_it_cannot_move() {
        let tmp = Temp::new();
        let old = tmp.0.join("old/netmap.db");
        std::fs::create_dir(old.parent().unwrap()).unwrap();
        std::fs::write(&old, "this is not a database, and it is longer than a header").unwrap();
        tmp.store().adopt_old();
        assert_eq!(tmp.store().with(times).unwrap(), [0u64; 0]);
        assert!(old.exists());

        let (old, db) = old_history(&Temp::new(), &[(NET, 100, &[])]);
        drop(db);
        let mut locked = locked_store();
        locked.old = old.clone();
        locked.adopt_old();
        assert_eq!(locked.with(times).unwrap_err(), cz_hub::vault::LOCKED);
    }

    #[test]
    fn round_trip_history_and_prune() {
        let tmp = Temp::new();
        let mut db = Db::open(&tmp.0.join("netmap.db")).unwrap();
        let (prev, _) = parse_document(&read_fixture("netmap/nmap_F_10.0.20.0_24_prev.xml").unwrap());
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
        assert_eq!(db.history("10.0.20.0/24").unwrap().len() as i64, KEEP_PER_CIDR);
        assert!(db.hosts(a).unwrap().is_empty(), "pruned scans drop their hosts");
    }
}
