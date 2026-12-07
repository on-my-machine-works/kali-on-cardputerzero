//! Scan history in `~/.local/share/cz-deck/netmap.db`.
//!
//! One `hosts` row per host per scan: (network_cidr, scan_id, timestamp,
//! host_ip, mac, vendor, hostname, open_ports_json), plus a `scans` row with
//! the preset and command so diffs know whether ports were probed.

use cz_hub::store::{self, rusqlite};
use rusqlite::{params, Connection};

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

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open() -> rusqlite::Result<Self> {
        Self::init(store::open("netmap.db")?)
    }

    pub fn open_memory() -> rusqlite::Result<Self> {
        Self::init(store::open_memory()?)
    }

    fn init(conn: Connection) -> rusqlite::Result<Self> {
        store::migrate(&conn, MIGRATIONS)?;
        Ok(Self { conn })
    }

    pub fn save_scan(&mut self, cidr: &str, preset: &str, ts: u64, command: &str, hosts: &[Host]) -> rusqlite::Result<i64> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO scans(network_cidr, preset, timestamp, command, hosts_up) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![cidr, preset, ts as i64, command, hosts.len() as i64],
        )?;
        let id = tx.last_insert_rowid();
        {
            let mut st = tx.prepare(
                "INSERT INTO hosts(network_cidr, scan_id, timestamp, host_ip, mac, vendor, hostname, open_ports_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for h in hosts {
                let ports = serde_json::to_string(&h.ports).unwrap_or_else(|_| "[]".into());
                st.execute(params![cidr, id, ts as i64, h.ip, h.mac, h.vendor, h.hostname, ports])?;
            }
        }
        tx.execute(
            "DELETE FROM scans WHERE network_cidr = ?1 AND id NOT IN
               (SELECT id FROM scans WHERE network_cidr = ?1 ORDER BY timestamp DESC, id DESC LIMIT ?2)",
            params![cidr, KEEP_PER_CIDR],
        )?;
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
        Ok(self.history(cidr)?.into_iter().find(|m| before.is_none_or(|b| m.id < b)))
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
mod tests {
    use super::*;
    use crate::scan::parse_document;
    use cz_runner::fixture::read_fixture;

    #[test]
    fn round_trip_history_and_prune() {
        let mut db = Db::open_memory().unwrap();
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
