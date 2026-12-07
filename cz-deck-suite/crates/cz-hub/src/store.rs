//! SQLite helpers for app-local history (`~/.local/share/cz-deck/*.db`).
//!
//! WAL + `synchronous=NORMAL` keeps writes to one fsync per checkpoint on the
//! SD card; `busy_timeout` lets two apps share a database file.

use std::path::{Path, PathBuf};

pub use rusqlite;
use rusqlite::Connection;

/// `$CZ_DATA_DIR`, else `$XDG_DATA_HOME/cz-deck`, else `~/.local/share/cz-deck`.
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("CZ_DATA_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if let Some(d) = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        return Path::new(&d).join("cz-deck");
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from).unwrap_or_else(|| "/home/kali".into());
    home.join(".local/share/cz-deck")
}

/// Open (creating) `<data_dir>/<name>` with cz-deck's pragmas.
pub fn open(name: &str) -> rusqlite::Result<Connection> {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    open_at(&dir.join(name))
}

pub fn open_at(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    tune(&conn)?;
    Ok(conn)
}

/// In-memory database with the same pragmas (tests).
pub fn open_memory() -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    tune(&conn)?;
    Ok(conn)
}

fn tune(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(std::time::Duration::from_millis(2000))?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; PRAGMA cache_size=-512;")?;
    Ok(())
}

/// Apply `steps[user_version..]` in order, bumping `PRAGMA user_version`.
pub fn migrate(conn: &Connection, steps: &[&str]) -> rusqlite::Result<()> {
    let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in steps.iter().enumerate().skip(v.max(0) as usize) {
        conn.execute_batch(&format!("BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;", i + 1))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_apply_once() {
        let c = open_memory().unwrap();
        let steps = ["CREATE TABLE a (x INTEGER)", "ALTER TABLE a ADD COLUMN y TEXT"];
        migrate(&c, &steps).unwrap();
        migrate(&c, &steps).unwrap();
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 2);
        c.execute("INSERT INTO a (x, y) VALUES (1, 'z')", []).unwrap();
    }
}
