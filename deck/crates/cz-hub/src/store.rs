//! SQLite helpers for app history in `~/captures/<app>/`.
//!
//! An app opens its file for one operation and closes it again, so that the
//! storage vault can lock. A rollback journal leaves no `-wal` or `-shm` file
//! behind; `busy_timeout` lets two apps share a database file.

use std::path::Path;

pub use rusqlite;
use rusqlite::Connection;

/// Open (creating) `path` with cz-deck's pragmas. A file in WAL mode is
/// checkpointed and loses its sidecars.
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
    conn.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA cache_size=-512;")?;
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
