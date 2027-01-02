//! Shared SQLite connection settings, and a small pool with one writer and a few readers.
//!
//! Stores that open per call use [`configure`] and [`enable_wal`]. A store with
//! concurrent readers uses [`DbPool`].
//!
//! The 20 MiB configured-slot budget includes `rag_sqlite/reader.rs`
//! (4 idle readers at up to 1 MiB each). It is not a process memory cap.
//! A blocked WAL switch fails closed with SQLITE_BUSY for file-backed stores
//! except legacy vector shards. In-memory databases cannot enable WAL.
//! W3b/W9 will wire the hot_backup and restore_verified APIs to CLI/HTTP callers.
#![forbid(unsafe_code)]

use crate::{ports::memory_profile, storage, store_migration::verify_schema_version};
use rusqlite::{Connection, Error, OpenFlags, Result, Transaction, TransactionBehavior};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError, TryLockError},
    time::Duration,
};

/// Minimum for general pool users. Analytics has its own fail-open deadline.
pub(crate) const MIN_BUSY_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// `PRAGMA optimize` mask: bounded `ANALYZE` (0x02) that considers every table (0x10000).
const OPTIMIZE_ON_OPEN: i64 = 0x10002;
// Two pools (blackboard and compact index) each keep one writer and four readers.
// Allow a reader and writer each for docs, schedules, telemetry and vectors,
// plus analytics. SQLite negative cache_size is a target in KiB, not an RSS cap.
const READERS: usize = 4;
const CACHE_KIB: i64 = 1024;
const READER_KIB: i64 = 192;
// Inbox, active + archived receipts, rates and both ledger filenames.
// Budget an owner connection and a maintenance connection for each.
pub(crate) const SNAPSHOT_KIB: i64 = 256;
const SNAPSHOT_STORES: i64 = 5;
/// Maximum idle read-only connections retained by `rag_sqlite/reader.rs`.
pub(crate) const RAG_READERS: usize = 4;
/// Per-reader SQLite page cache ceiling (KiB) for `rag_sqlite/reader.rs`.
pub(crate) const RAG_READER_KIB: i64 = 1024;
/// Unified configured-slot SQLite page cache budget (KiB), including `rag_sqlite/reader.rs`.
pub(crate) const TOTAL_BUDGET_KIB: i64 = 20 * 1024;
const _: () = assert!(
    2 * (CACHE_KIB + READERS as i64 * READER_KIB)
        + 5 * 2 * CACHE_KIB
        + SNAPSHOT_STORES * 2 * SNAPSHOT_KIB
        + RAG_READERS as i64 * RAG_READER_KIB
        <= TOTAL_BUDGET_KIB
);

/// What a power loss may cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Durability {
    /// Require full sync in both rollback journal and WAL modes.
    Full,
    /// Recent commits may be lost. For data that can be rebuilt or done without.
    /// Safe from corruption only in WAL mode.
    Relaxed,
}

/// Apply the shared settings. Changes no byte of the database.
pub(crate) fn configure(conn: &Connection, busy: Duration, durability: Durability) -> Result<()> {
    // Schedule state owns a v1 schema. The other shared stores are unversioned.
    let name = conn.path().and_then(|p| Path::new(p).file_name());
    let supported = i64::from(name.is_some_and(|n| n == "schedule-state.sqlite3"));
    configure_connection(conn, busy.max(MIN_BUSY_TIMEOUT), durability, supported)
}

/// Analytics has a shorter fail-open deadline than the general-purpose pool.
pub(crate) fn configure_connection(
    conn: &Connection,
    busy: Duration,
    durability: Durability,
    supported: i64,
) -> Result<()> {
    conn.busy_timeout(busy.min(MAX_BUSY_TIMEOUT))?;
    verify_schema_version(conn, supported)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON;")?;
    // Preserve smaller device budgets and the profile's Windows mmap_size=0.
    let mut profile = memory_profile::active_profile();
    profile.cache_size_kib = profile.cache_size_kib.max(-CACHE_KIB);
    profile.apply_to_connection(conn)?;
    let synchronous = match durability {
        Durability::Full => "FULL",
        Durability::Relaxed => "NORMAL",
    };
    conn.pragma_update(None, "synchronous", synchronous)
}

pub(crate) fn enable_wal(conn: &Connection, busy: Duration) -> Result<bool> {
    let enabled = fw_core::coach_sqlite::enable_wal(conn, busy.min(MAX_BUSY_TIMEOUT))?;
    // A successful switch preserves the synchronous policy set by configure.
    if !enabled {
        conn.pragma_update(None, "synchronous", "FULL")?;
    }
    // In-memory schedules cannot use WAL. Legacy vector shards retry a
    // pinned rollback journal on the next write and keep FULL until then.
    if !enabled && let Some(path) = conn.path().filter(|p| !p.is_empty()) {
        let name = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.contains(".vectors") && name.ends_with(".sqlite3") {
            return Ok(false);
        }
        return Err(Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("could not enable WAL".into()),
        ));
    }
    Ok(enabled)
}

/// Lock out competing upgrades before reading the version used for DDL or writes.
pub(crate) fn write_transaction(conn: &mut Connection, supported: i64) -> Result<Transaction<'_>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    verify_schema_version(&tx, supported)?;
    Ok(tx)
}

/// One database file, opened on first use. Writers in this process take turns;
/// writers in other processes wait on SQLite's lock.
pub(crate) struct DbPool {
    path: PathBuf,
    /// Idempotent `CREATE … IF NOT EXISTS` statements.
    schema: &'static str,
    busy: Duration,
    durability: Durability,
    readers: [Mutex<Option<Connection>>; READERS],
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
            busy: busy.clamp(MIN_BUSY_TIMEOUT, MAX_BUSY_TIMEOUT),
            durability,
            writer: Mutex::new(None),
            readers: std::array::from_fn(|_| Mutex::new(None)),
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
        enable_wal(&conn, self.busy)?;
        let tx = write_transaction(&mut conn, 0)?;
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
        let tx = write_transaction(&mut conn, 0)?;
        let value = f(&tx)?;
        tx.commit()?;
        *slot = Some(conn);
        Ok(value)
    }

    /// Run `f` against one snapshot. `None` when the database does not exist.
    /// Keep `f` short: an open snapshot stops the WAL from being reset.
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<Option<T>> {
        // Overflow reads never wait on another reader or retain a page cache.
        let mut slot = self.readers.iter().find_map(|s| match s.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        });
        let idle = slot.as_mut().and_then(|s| s.take());
        let Some(mut conn) = idle.map_or_else(|| self.open_reader(), |conn| Ok(Some(conn)))? else {
            return Ok(None);
        };
        conn.pragma_update(
            None,
            "cache_size",
            if slot.is_some() { -READER_KIB } else { 0 },
        )?;
        let tx = conn.transaction()?;
        verify_schema_version(&tx, 0)?;
        let value = f(&tx)?;
        tx.finish()?;
        if let Some(mut slot) = slot {
            *slot = Some(conn);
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
    fn panic_during_read_does_not_retire_the_reader_slot() {
        let dir = TempDir::new("reader-panic");
        let db = pool(&dir);
        db.write(|_| Ok(())).unwrap();
        let panic = std::panic::catch_unwind(|| {
            let _ = db.read::<()>(|_| panic!("interrupted read"));
        });
        assert!(panic.is_err());
        assert!(db.readers[0].is_poisoned());
        assert!(lock(&db.readers[0]).is_none());
        assert_eq!(db.read(|c| Ok(number(c, "query_only"))).unwrap(), Some(1));
        assert!(lock(&db.readers[0]).is_some());
    }

    #[test]
    fn wal_budget_includes_readers_analytics_and_snapshots() {
        let dir = TempDir::new("orbis-sqlite-cache");
        let mut total = 0;
        let mut open = Vec::new();
        for name in [
            "blackboard.sqlite3",
            "binary_compact.sqlite3",
            "docs.sqlite3",
            "schedule-state.sqlite3",
            "telemetry.sqlite",
            "symbols.vectors.sqlite3",
        ] {
            let path = dir.path().join(name);
            let db = Connection::open(&path).unwrap();
            for (policy, expected) in [(Durability::Full, 2), (Durability::Relaxed, 1)] {
                configure(&db, Duration::MAX, policy).unwrap();
                assert!(enable_wal(&db, Duration::MAX).unwrap());
                assert_eq!(number(&db, "synchronous"), expected);
            }
            assert_eq!(number(&db, "busy_timeout"), 5000);
            assert_eq!(
                db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
                    .unwrap(),
                "wal"
            );
            #[cfg(windows)]
            assert_eq!(number(&db, "mmap_size"), 0);
            let kib = -number(&db, "cache_size");
            assert!(kib > 0);
            total += kib;
            if matches!(name, "blackboard.sqlite3" | "binary_compact.sqlite3") {
                let pool = DbPool::new(path, SCHEMA, MIN_BUSY_TIMEOUT, Durability::Relaxed);
                fn readers(pool: &DbPool, n: usize) -> i64 {
                    pool.read(|c| {
                        let kib = -number(c, "cache_size");
                        if n == 0 {
                            assert_eq!(kib, 0);
                            return Ok(0);
                        }
                        assert!(kib > 0);
                        Ok(kib + readers(pool, n - 1))
                    })
                    .unwrap()
                    .unwrap()
                }
                total += readers(&pool, READERS);
            } else {
                let reader =
                    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
                configure(&reader, MIN_BUSY_TIMEOUT, Durability::Relaxed).unwrap();
                total -= number(&reader, "cache_size");
                open.push(reader);
            }
            open.push(db);
        }
        let store = crate::analytics_sqlite::AnalyticsStore::for_state_dir(dir.path());
        let writer = store.open_rw().unwrap();
        total -= number(&writer, "cache_size");
        total -= store
            .with_ro(|c| Ok(number(c, "cache_size")))
            .unwrap()
            .unwrap();
        for index in 0..SNAPSHOT_STORES {
            let path = dir.path().join(format!("snapshot-{index}.sqlite3"));
            for _ in 0..2 {
                let conn = crate::token_economics::state_store::open(
                    &path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
                ).unwrap();
                total -= number(&conn, "cache_size");
                open.push(conn);
            }
        }
        let rag_sizes =
            crate::rag_sqlite::reader::tests::fixture_reader_cache_kib(dir.path(), RAG_READERS);
        assert_eq!(rag_sizes.len(), RAG_READERS);
        let mut rag_total = 0;
        for kib in rag_sizes {
            assert!((1..=RAG_READER_KIB).contains(&kib));
            rag_total += kib;
        }
        assert!(rag_total <= RAG_READERS as i64 * RAG_READER_KIB);
        total += rag_total;
        assert!(total <= TOTAL_BUDGET_KIB, "{total} KiB > {TOTAL_BUDGET_KIB} KiB");
    }

    #[test]
    fn pooled_connections_recheck_after_external_upgrade() {
        let dir = TempDir::new("orbis-pool-version");
        let pool = pool(&dir);
        pool.write(|_| Ok(())).unwrap();
        pool.read(|_| Ok(())).unwrap();
        let other = Connection::open(pool.path()).unwrap();
        other.pragma_update(None, "user_version", 1).unwrap();
        assert!(pool.write::<()>(|_| panic!("unexpected write")).is_err());
        assert!(pool.read::<()>(|_| panic!("unexpected read")).is_err());
        assert_eq!(number(&other, "user_version"), 1);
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
                    assert_eq!(r.get::<_, i64>(0)?, 0);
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
        assert!(!enable_wal(&conn, Duration::ZERO).unwrap());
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
