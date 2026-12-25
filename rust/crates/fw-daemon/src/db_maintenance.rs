// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! Bounded maintenance for caller-owned writable SQLite databases.
#![forbid(unsafe_code)]

use rusqlite::{Connection, OpenFlags, Result, ffi};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

/// Retained journal size after a reset. Active WALs can grow past this limit.
pub const JOURNAL_SIZE_LIMIT_BYTES: i64 = 128 * 1024 * 1024;
/// Cadence for background SQLite maintenance on the primary daemon.
pub const DEFAULT_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30 * 60);
const MAINTENANCE_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
const RECLAIM_PAGES_PER_PASS: usize = 1024;

/// A truncate checkpoint can be deferred by a reader holding an older snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkpoint {
    Truncated,
    Busy,
    NoWal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreOutcome {
    Maintained(Checkpoint),
    SkippedMissing,
    Failed { hint: &'static str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreReport {
    pub id: &'static str,
    pub rel_path: &'static str,
    pub outcome: StoreOutcome,
}

fn cannot_open_hint() -> &'static str {
    let err = rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_CANTOPEN), None);
    crate::user_facing_errors::database_error(&err)
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut raw = OsString::from(path.as_os_str());
    raw.push(suffix);
    PathBuf::from(raw)
}

pub(crate) fn maintain_with_opener(
    state_dir: &Path,
    rel_path: &str,
    opener: impl FnOnce(&Path, OpenFlags) -> Result<Connection>,
) -> StoreOutcome {
    let path = state_dir.join(rel_path);
    if crate::storage::verify_dir_no_reparse(state_dir).is_err() {
        return StoreOutcome::Failed {
            hint: cannot_open_hint(),
        };
    }
    if let Some(parent) = path.parent()
        && parent != state_dir
        && crate::storage::verify_dir_no_reparse(parent).is_err()
    {
        return StoreOutcome::Failed {
            hint: cannot_open_hint(),
        };
    }
    match crate::storage::regular_exists_no_follow(&path) {
        Ok(false) => return StoreOutcome::SkippedMissing,
        Ok(true) => {}
        Err(_) => {
            return StoreOutcome::Failed {
                hint: cannot_open_hint(),
            };
        }
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        if crate::storage::regular_exists_no_follow(&sidecar_path(&path, suffix)).is_err() {
            return StoreOutcome::Failed {
                hint: cannot_open_hint(),
            };
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = match opener(&path, flags) {
        Ok(conn) => conn,
        Err(err) => {
            return StoreOutcome::Failed {
                hint: crate::user_facing_errors::database_error(&err),
            };
        }
    };
    if let Err(err) = conn
        .busy_timeout(MAINTENANCE_BUSY_TIMEOUT)
        .and_then(|()| conn.pragma_update(None, "trusted_schema", "OFF"))
    {
        return StoreOutcome::Failed {
            hint: crate::user_facing_errors::database_error(&err),
        };
    }
    match maintain(&conn) {
        Ok(cp) => StoreOutcome::Maintained(cp),
        Err(err) => StoreOutcome::Failed {
            hint: crate::user_facing_errors::database_error(&err),
        },
    }
}

fn dispatch_canonical_store(state_dir: &Path, id: &str) -> Option<StoreOutcome> {
    match id {
        "prompt_turns" => Some(crate::web_host_routes::durable_turn::maintain_store(
            state_dir,
        )),
        "project_memory" => Some(crate::project_memory::maintain_store(state_dir)),
        "backlog" => Some(crate::backlog::maintain_store(state_dir)),
        "provider_outages" => Some(crate::provider_outage::maintain_store(state_dir)),
        "schedule_state" => Some(crate::schedules::state_db::maintain_store(state_dir)),
        "delivery_obligations" => Some(crate::delivery_ledger::maintain_store(state_dir)),
        "rag_binary_compact" => Some(crate::rag_binary_compact::maintain_store(state_dir)),
        "trace_history" => Some(crate::trace_history::maintain_store(state_dir)),
        "analytics" => Some(crate::analytics_sqlite::maintain_store(state_dir)),
        _ => None,
    }
}

/// Run bounded maintenance across every existing canonical SQLite store
/// registered in [`crate::store_registry`], opening each database only through
/// its registered owner module. Missing databases are skipped and never
/// created; symlinked directories, databases or sidecars fail closed.
pub fn maintain_canonical_stores(state_dir: &Path) -> Vec<StoreReport> {
    crate::store_registry::active_stores()
        .filter(|spec| spec.authority == crate::store_registry::Authority::CanonicalSqlite)
        .map(|spec| StoreReport {
            id: spec.id,
            rel_path: spec.rel_path,
            outcome: dispatch_canonical_store(state_dir, spec.id).unwrap_or(StoreOutcome::Failed {
                hint: cannot_open_hint(),
            }),
        })
        .collect()
}

struct InFlightGuard(Arc<AtomicBool>);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Non-blocking periodic trigger for [`maintain_canonical_stores`] used by the
/// primary daemon loop.
pub struct DbMaintenanceTicker {
    state_dir: PathBuf,
    interval: Duration,
    next_due: Mutex<Instant>,
    in_flight: Arc<AtomicBool>,
}

impl DbMaintenanceTicker {
    pub fn new(state_dir: PathBuf) -> Self {
        Self::with_interval(state_dir, DEFAULT_MAINTENANCE_INTERVAL)
    }

    pub fn with_interval(state_dir: PathBuf, interval: Duration) -> Self {
        Self {
            state_dir,
            interval,
            next_due: Mutex::new(Instant::now() + interval),
            in_flight: Arc::new(AtomicBool::new(false)),
        }
    }

    /// `permit` is held until the started pass ends.
    pub fn spawn_tick_if_due(&self, permit: impl Send + 'static) -> bool {
        let now = Instant::now();
        {
            let mut due = self.next_due.lock().unwrap_or_else(|e| e.into_inner());
            if now < *due {
                return false;
            }
            if self
                .in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return false;
            }
            *due = now + self.interval;
        }
        let dir = self.state_dir.clone();
        let flag = Arc::clone(&self.in_flight);
        let spawned = thread::Builder::new()
            .name("db-maintenance".into())
            .spawn(move || {
                let _guard = (InFlightGuard(flag), permit);
                for report in maintain_canonical_stores(&dir) {
                    if let StoreOutcome::Failed { hint } = report.outcome {
                        eprintln!("db-maintenance [{}]: {hint}", report.id);
                    }
                }
            });
        if spawned.is_err() {
            self.in_flight.store(false, Ordering::Release);
            return false;
        }
        true
    }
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

    #[test]
    fn canonical_store_pass_skips_missing_and_truncates_existing_wal() {
        let dir = std::env::temp_dir()
            .join(format!("orbis-dbm-stores-{:x}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let turns_path = dir.join("prompt-turns.sqlite3");
        let db = Connection::open(&turns_path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);",
        )
        .unwrap();
        drop(db);

        let reports = maintain_canonical_stores(&dir);
        let turns = reports.iter().find(|r| r.id == "prompt_turns").unwrap();
        assert_eq!(turns.outcome, StoreOutcome::Maintained(Checkpoint::Truncated));
        let backlog = reports.iter().find(|r| r.id == "backlog").unwrap();
        assert_eq!(backlog.outcome, StoreOutcome::SkippedMissing);
        assert!(!dir.join("backlog.sqlite3").exists());
        let docs = reports.iter().find(|r| r.id == "project_memory").unwrap();
        assert_eq!(docs.outcome, StoreOutcome::SkippedMissing);
        assert!(!dir.join("index").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn canonical_store_pass_maps_corrupt_file_to_user_facing_hint() {
        let dir = std::env::temp_dir()
            .join(format!("orbis-dbm-bad-{:x}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("backlog.sqlite3"), b"not a valid sqlite database").unwrap();

        let reports = maintain_canonical_stores(&dir);
        let backlog = reports.iter().find(|r| r.id == "backlog").unwrap();
        match backlog.outcome {
            StoreOutcome::Failed { hint } => {
                assert!(hint.contains("SQLITE_NOTADB"), "unexpected hint: {hint}");
            }
            other => panic!("expected Failed(SQLITE_NOTADB), got {other:?}"),
        }

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ticker_respects_interval_and_runs_background_pass() {
        let dir = std::env::temp_dir()
            .join(format!("orbis-dbm-tick-{:x}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("backlog.sqlite3");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE t(x); INSERT INTO t VALUES(42);",
        )
        .unwrap();
        let wal = sidecar_path(&db_path, "-wal");
        assert!(
            std::fs::metadata(&wal).unwrap().len() > 0,
            "WAL must be non-empty before background maintenance runs"
        );

        let future = DbMaintenanceTicker::with_interval(dir.clone(), Duration::from_secs(3600));
        assert!(!future.spawn_tick_if_due(()));

        let due = DbMaintenanceTicker::with_interval(dir.clone(), Duration::ZERO);
        due.in_flight.store(true, Ordering::Release);
        assert!(!due.spawn_tick_if_due(()), "must not overlap in-flight pass");
        due.in_flight.store(false, Ordering::Release);

        assert!(due.spawn_tick_if_due(()));
        for _ in 0..100 {
            if !due.in_flight.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!due.in_flight.load(Ordering::Acquire));
        assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
        drop(db);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn canonical_store_pass_fails_closed_on_dangling_parent_and_sidecar_redirects() {
        let dir = std::env::temp_dir()
            .join(format!("orbis-dbm-redir-{:x}", getrandom::u64().unwrap()));
        let target = dir.join("real-target");
        std::fs::create_dir_all(&target).unwrap();

        let _dangling_index =
            crate::storage::tests::RedirectGuard::new(dir.join("index"), &dir.join("missing"));
        let db_path = dir.join("backlog.sqlite3");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch("CREATE TABLE t(x);").unwrap();
        drop(db);
        let _wal_redirect =
            crate::storage::tests::RedirectGuard::new(sidecar_path(&db_path, "-wal"), &target);

        let reports = maintain_canonical_stores(&dir);
        let docs = reports.iter().find(|r| r.id == "project_memory").unwrap();
        match docs.outcome {
            StoreOutcome::Failed { hint } => assert!(hint.contains("SQLITE_CANTOPEN")),
            other => panic!("dangling index redirect must fail closed, got {other:?}"),
        }
        let backlog = reports.iter().find(|r| r.id == "backlog").unwrap();
        match backlog.outcome {
            StoreOutcome::Failed { hint } => assert!(hint.contains("SQLITE_CANTOPEN")),
            other => panic!("redirected -wal sidecar must fail closed, got {other:?}"),
        }

        drop(_wal_redirect);
        drop(_dangling_index);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_canonical_sqlite_store_has_an_owner_dispatcher() {
        let dir = std::env::temp_dir()
            .join(format!("orbis-dbm-cov-{:x}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        for spec in crate::store_registry::active_stores()
            .filter(|s| s.authority == crate::store_registry::Authority::CanonicalSqlite)
        {
            assert_eq!(
                dispatch_canonical_store(&dir, spec.id),
                Some(StoreOutcome::SkippedMissing),
                "missing maintenance dispatcher for canonical sqlite store {}",
                spec.id
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
