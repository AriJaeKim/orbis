// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! Bounded maintenance for caller-owned writable SQLite databases.
#![forbid(unsafe_code)]

use rusqlite::{Connection, Result};

/// Retained journal size after a reset. Active WALs can grow past this limit.
pub const JOURNAL_SIZE_LIMIT_BYTES: i64 = 128 * 1024 * 1024;
const RECLAIM_PAGES_PER_PASS: usize = 1024;

/// A truncate checkpoint can be deferred by a reader holding an older snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkpoint {
    Truncated,
    Busy,
    NoWal,
}

/// Run outside a transaction. The caller selects WAL and sets its busy timeout.
/// Incremental vacuum is a no-op for databases without incremental auto-vacuum.
pub fn maintain(conn: &Connection) -> Result<Checkpoint> {
    if !conn.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    conn.pragma_update(Some("main"), "journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES)?;
    // Consume every row: SQLite advances incremental vacuum as the VM is stepped.
    let sql = format!("PRAGMA main.incremental_vacuum({RECLAIM_PAGES_PER_PASS})");
    let mut vacuum = conn.prepare(&sql)?;
    let mut rows = vacuum.query([])?;
    while rows.next()?.is_some() {}
    conn.query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |row| {
        let busy: bool = row.get(0)?;
        let frames: i64 = row.get(1)?;
        Ok(if busy {
            Checkpoint::Busy
        } else if frames < 0 {
            Checkpoint::NoWal
        } else {
            Checkpoint::Truncated
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn pragma(conn: &Connection, name: &str) -> i64 {
        conn.pragma_query_value(None, name, |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn incremental_pass_is_bounded_and_preserves_live_rows() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA page_size=1024; PRAGMA auto_vacuum=INCREMENTAL;
            CREATE TABLE keep(value); INSERT INTO keep VALUES('retained');
            CREATE TABLE waste(value); INSERT INTO waste VALUES(zeroblob(2097152)); DROP TABLE waste;").unwrap();
        let before = pragma(&db, "freelist_count");
        assert!(before > RECLAIM_PAGES_PER_PASS as i64);
        assert_eq!(maintain(&db).unwrap(), Checkpoint::NoWal);
        let freed = before - pragma(&db, "freelist_count");
        assert_eq!(freed, RECLAIM_PAGES_PER_PASS as i64);
        assert_eq!(pragma(&db, "journal_size_limit"), JOURNAL_SIZE_LIMIT_BYTES);
        assert_eq!(
            db.query_row("SELECT value FROM keep", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "retained"
        );
    }

    #[test]
    fn leaves_caller_transaction_intact() {
        let mut db = Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        assert!(maintain(&tx).is_err());
        assert!(!tx.is_autocommit());
    }

    #[test]
    fn wal_checkpoint_retries_after_reader_releases_snapshot() {
        let path =
            std::env::temp_dir().join(format!("orbis-wal-{:x}.sqlite", getrandom::u64().unwrap()));
        let db = Connection::open(&path).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE items(id); INSERT INTO items VALUES(1);",
        )
        .unwrap();
        let reader = Connection::open(&path).unwrap();
        reader.execute_batch("BEGIN; SELECT * FROM items;").unwrap();
        db.execute("INSERT INTO items VALUES(2)", []).unwrap();
        let wal = path.with_extension("sqlite-wal");
        assert_eq!(maintain(&db).unwrap(), Checkpoint::Busy);
        assert!(std::fs::metadata(&wal).unwrap().len() > 0);
        reader.execute_batch("COMMIT").unwrap();
        assert_eq!(maintain(&db).unwrap(), Checkpoint::Truncated);
        assert_eq!(std::fs::metadata(wal).unwrap().len(), 0);
        assert_eq!(pragma(&db, "journal_size_limit"), JOURNAL_SIZE_LIMIT_BYTES);
        assert_eq!(pragma(&db, "auto_vacuum"), 0);
        assert_eq!(
            reader
                .query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        drop(reader);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
