//! Shared SQLite connection settings, and a small pool with one writer and a few readers.
//!
//! Stores that open per call use [`configure`] and [`enable_wal`]. A store with
//! concurrent readers uses [`DbPool`].
#![forbid(unsafe_code)]

use crate::{ports::memory_profile, storage};
pub(crate) use fw_core::coach_sqlite::enable_wal;
use rusqlite::{Connection, Error, OpenFlags, Result, TransactionBehavior};
use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// No store waits less than this for a lock.
pub(crate) const MIN_BUSY_TIMEOUT: Duration = Duration::from_millis(500);
/// Mapped pages stop a checkpoint from shrinking a file on Windows.
#[cfg(windows)]
const WINDOWS_MMAP_BYTES: i64 = 0;
/// `PRAGMA optimize` mask: bounded `ANALYZE` (0x02) that considers every table (0x10000).
const OPTIMIZE_ON_OPEN: i64 = 0x10002;
/// Readers kept open between calls. More may run at once.
const MAX_IDLE_READERS: usize = 4;

/// What a power loss may cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Durability {
    /// Every commit reaches the disk. For data that exists nowhere else.
    Full,
    /// Recent commits may be lost. For data that can be rebuilt or done without.
    /// Safe from corruption only in WAL mode.
    Relaxed,
}

/// Apply the shared settings. Changes no byte of the database.
pub(crate) fn configure(conn: &Connection, busy: Duration, durability: Durability) -> Result<()> {
    conn.busy_timeout(busy.max(MIN_BUSY_TIMEOUT))?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON;")?;
    // Sets `temp_store` too: MEMORY, or FILE on low-memory devices.
    memory_profile::active_profile().apply_to_connection(conn)?;
    #[cfg(windows)]
    conn.pragma_update(None, "mmap_size", WINDOWS_MMAP_BYTES)?;
    let synchronous = match durability {
        Durability::Full => "FULL",
        Durability::Relaxed => "NORMAL",
    };
    conn.pragma_update(None, "synchronous", synchronous)
}

/// One database file, opened on first use. Writers in this process take turns;
/// writers in other processes wait on SQLite's lock.
pub(crate) struct DbPool {
    path: PathBuf,
    /// Idempotent `CREATE … IF NOT EXISTS` statements.
    schema: &'static str,
    busy: Duration,
    durability: Durability,
    idle_readers: Mutex<Vec<Connection>>,
    writer: Mutex<Option<Connection>>,
}

impl std::fmt::Debug for DbPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbPool")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// A panic cannot leave a half-used connection behind: `write` takes it out first.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DbPool {
    pub(crate) fn new(
        path: PathBuf,
        schema: &'static str,
        busy: Duration,
        durability: Durability,
    ) -> Self {
        Self {
            path,
            schema,
            busy: busy.max(MIN_BUSY_TIMEOUT),
            durability,
            writer: Mutex::new(None),
            idle_readers: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn unsafe_path(&self) -> Error {
        Error::InvalidPath(self.path.clone())
    }

    fn connect(&self, flags: OpenFlags) -> Result<Connection> {
        let flags = flags | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let conn = fw_core::coach_sqlite::open(&self.path, flags)?;
        configure(&conn, self.busy, self.durability)?;
        Ok(conn)
    }

    fn open_writer(&self) -> Result<Connection> {
        let dir = self.path.parent().ok_or_else(|| self.unsafe_path())?;
        storage::ensure_dir_no_reparse(dir).map_err(|_| self.unsafe_path())?;
        let mut conn =
            self.connect(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)?;
        if !enable_wal(&conn, self.busy)? {
            conn.pragma_update(None, "synchronous", "FULL")?;
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(self.schema)?;
        tx.commit()?;
        // Better query plans are optional, so a busy database is not an error.
        let _ = conn.pragma_update(None, "optimize", OPTIMIZE_ON_OPEN);
        Ok(conn)
    }

    /// `None` when the database does not exist. Never creates it.
    fn open_reader(&self) -> Result<Option<Connection>> {
        let dir = self.path.parent().ok_or_else(|| self.unsafe_path())?;
        if !dir.exists() {
            return Ok(None);
        }
        storage::verify_dir_no_reparse(dir).map_err(|_| self.unsafe_path())?;
        if !storage::regular_exists_no_follow(&self.path).map_err(|_| self.unsafe_path())? {
            return Ok(None);
        }
        // A read-only connection that closes last would leave the WAL file behind.
        let conn = self.connect(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.pragma_update(None, "query_only", true)?;
        Ok(Some(conn))
    }

    /// Run `f` in one `BEGIN IMMEDIATE` transaction, creating the database if needed.
    /// An error rolls back and closes the connection.
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut slot = lock(&self.writer);
        let mut conn = match slot.take() {
            Some(conn) => conn,
            None => self.open_writer()?,
        };
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        *slot = Some(conn);
        Ok(value)
    }

    /// Run `f` against one snapshot. `None` when the database does not exist.
    /// Keep `f` short: an open snapshot stops the WAL from being reset.
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<Option<T>> {
        let idle = lock(&self.idle_readers).pop();
        let Some(mut conn) = idle.map_or_else(|| self.open_reader(), |conn| Ok(Some(conn)))? else {
            return Ok(None);
        };
        let tx = conn.transaction()?;
        let value = f(&tx)?;
        tx.finish()?;
        let mut idle = lock(&self.idle_readers);
        if idle.len() < MAX_IDLE_READERS {
            idle.push(conn);
        }
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS ledger(
        id INTEGER PRIMARY KEY, writer INTEGER NOT NULL, half TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS ledger_writer ON ledger(writer);";

    fn pool(dir: &TempDir) -> DbPool {
        DbPool::new(
            dir.path().join("index/pool.sqlite3"),
            SCHEMA,
            Duration::from_secs(5),
            Durability::Relaxed,
        )
    }

    fn number(conn: &Connection, name: &str) -> i64 {
        conn.pragma_query_value(None, name, |r| r.get(0)).unwrap()
    }

    #[test]
    fn writer_and_reader_connections_carry_the_required_settings() {
        let dir = TempDir::new("fw-pool-pragmas");
        let pool = pool(&dir);
        let check = |conn: &Connection| {
            let mode: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
            assert_eq!(mode, "wal");
            assert!(number(conn, "busy_timeout") >= 500);
            assert_eq!(number(conn, "secure_delete"), 1);
            assert_eq!(number(conn, "trusted_schema"), 0);
            assert_eq!(number(conn, "auto_vacuum"), 2);
            let temp_store = memory_profile::active_profile().temp_store.pragma_value();
            let expected = if temp_store == "FILE" { 1 } else { 2 };
            assert_eq!(number(conn, "temp_store"), expected);
            #[cfg(windows)]
            {
                let mapped = conn.pragma_query(None, "mmap_size", |r| {
                    assert_eq!(r.get::<_, i64>(0)?, WINDOWS_MMAP_BYTES);
                    Ok(())
                });
                mapped?;
            }
            Ok(())
        };
        pool.write(|conn| {
            assert_eq!(number(conn, "journal_size_limit"), 16_777_216);
            check(conn)
        })
        .unwrap();
        pool.read(check).unwrap().unwrap();
        let denied = pool.read(|conn| conn.execute("DELETE FROM ledger", []));
        assert!(denied.is_err());
    }

    #[test]
    fn reopening_a_filled_database_collects_planner_statistics() {
        let dir = TempDir::new("fw-pool-optimize");
        let insert = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<500)
            INSERT INTO ledger(writer,half) SELECT i,'a' FROM n";
        pool(&dir).write(|conn| conn.execute(insert, [])).unwrap();
        let analyzed = pool(&dir).write(|conn| conn.table_exists(None, "sqlite_stat1"));
        assert!(analyzed.unwrap());
    }

    #[test]
    fn short_busy_timeouts_are_raised_to_the_minimum() {
        let conn = Connection::open_in_memory().unwrap();
        configure(&conn, Duration::ZERO, Durability::Full).unwrap();
        assert_eq!(number(&conn, "busy_timeout"), 500);
        assert_eq!(number(&conn, "synchronous"), 2);
        let pool = DbPool::new(PathBuf::new(), SCHEMA, Duration::ZERO, Durability::Full);
        assert_eq!(pool.busy, MIN_BUSY_TIMEOUT);
    }

    #[test]
    fn a_reader_that_closes_last_removes_the_wal_file() {
        let dir = TempDir::new("fw-pool-last-reader");
        let (writer, reader) = (pool(&dir), pool(&dir));
        writer.write(|_| Ok(())).unwrap();
        reader.read(|_| Ok(())).unwrap().unwrap();
        let wal = dir.path().join("index/pool.sqlite3-wal");
        drop(writer);
        assert!(wal.exists());
        drop(reader);
        assert!(!wal.exists());
    }

    #[test]
    fn reading_a_missing_database_creates_nothing() {
        let dir = TempDir::new("fw-pool-missing");
        assert!(pool(&dir).read(|_| Ok(())).unwrap().is_none());
        assert!(!dir.path().join("index").exists());
    }

    #[test]
    fn failed_write_rolls_back_and_the_pool_recovers() {
        let dir = TempDir::new("fw-pool-rollback");
        let pool = pool(&dir);
        let insert = "INSERT INTO ledger(writer,half) VALUES(1,'a')";
        let failed: Result<()> = pool.write(|conn| {
            conn.execute(insert, [])?;
            Err(Error::InvalidQuery)
        });
        assert!(failed.is_err());
        pool.write(|conn| conn.execute(insert, [])).unwrap();
        let count = pool
            .read(|conn| conn.query_row("SELECT count(*) FROM ledger", [], |r| r.get::<_, i64>(0)));
        assert_eq!(count.unwrap(), Some(1));
    }

    /// Each writer has its own pool, so the writers contend on SQLite's file lock
    /// as separate processes do, not on the pool's mutex.
    #[test]
    fn sixteen_readers_and_four_writers_see_no_busy_error() {
        const READERS: usize = 16;
        const WRITERS: usize = 4;
        const WRITES_EACH: usize = 100;
        let dir = TempDir::new("fw-pool-stress");
        let shared = pool(&dir);
        shared.write(|_| Ok(())).unwrap();
        let start = Barrier::new(READERS + WRITERS);
        let done = AtomicBool::new(false);
        let (busy, reads) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let settle = |result: Result<()>| {
            if let Err(e) = result {
                assert!(fw_core::coach_sqlite::is_busy(&e), "unexpected error: {e}");
                busy.fetch_add(1, Ordering::Relaxed);
            }
        };
        std::thread::scope(|scope| {
            for _ in 0..READERS {
                scope.spawn(|| {
                    start.wait();
                    while !done.load(Ordering::Acquire) {
                        settle(
                            shared
                                .read(|conn| {
                                    // A commit writes both halves, so a snapshot never splits them.
                                    let odd: i64 = conn.query_row(
                                        "SELECT count(*) % 2 FROM ledger",
                                        [],
                                        |r| r.get(0),
                                    )?;
                                    assert_eq!(odd, 0);
                                    Ok(())
                                })
                                .map(|_| ()),
                        );
                        reads.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
            let writers: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let (dir, start, settle) = (&dir, &start, &settle);
                    scope.spawn(move || {
                        let own = pool(dir);
                        start.wait();
                        for _ in 0..WRITES_EACH {
                            settle(own.write(|conn| {
                                // Read first: a deferred transaction would fail here.
                                conn.query_row("SELECT count(*) FROM ledger", [], |_| Ok(()))?;
                                for half in ["a", "b"] {
                                    conn.execute(
                                        "INSERT INTO ledger(writer,half) VALUES(?1,?2)",
                                        (writer as i64, half),
                                    )?;
                                }
                                Ok(())
                            }));
                        }
                    })
                })
                .collect();
            let results: Vec<_> = writers.into_iter().map(|w| w.join()).collect();
            done.store(true, Ordering::Release);
            assert!(results.iter().all(std::result::Result::is_ok));
        });
        assert_eq!(busy.into_inner(), 0, "SQLITE_BUSY reached a caller");
        assert!(reads.into_inner() >= READERS);
        let rows = shared
            .read(|c| c.query_row("SELECT count(*) FROM ledger", [], |r| r.get::<_, i64>(0)))
            .unwrap();
        assert_eq!(rows, Some((WRITERS * WRITES_EACH * 2) as i64));
    }
}
