// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! Bounded maintenance for caller-owned writable SQLite databases.
//!
//! Each pass checkpoints passively, which never blocks a reader or writer. It escalates
//! to `RESTART` when the WAL stays pinned, or to `TRUNCATE` when the WAL grows too large
//! or still holds deleted data. Both hold the write lock while they wait for readers, so
//! a pass runs at most one of them, for less than `sqlite_pool::MIN_BUSY_TIMEOUT`. A
//! reader that never finishes still pins the WAL: no checkpoint can shrink it then, and
//! the pass reports [`Checkpoint::Busy`].
#![forbid(unsafe_code)]

use fw_core::coach_sqlite::{self, Health, JOURNAL_SIZE_LIMIT_BYTES};
use rusqlite::{Connection, OpenFlags, Result, ffi};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

/// Cadence for background SQLite maintenance on the primary daemon.
pub const DEFAULT_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Lets the daemon finish starting before the first pass checks every store.
const STARTUP_DELAY: Duration = Duration::from_secs(30);
/// Must stay below `sqlite_pool::MIN_BUSY_TIMEOUT`, or a waiting checkpoint could make
/// a writer give up.
const MAINTENANCE_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
/// Also the smallest free list worth a write transaction. 1 MiB at 4 KiB pages.
const RECLAIM_PAGES_PER_PASS: i64 = 256;
/// Free pages in a database that cannot reclaim them before the log mentions it.
const LEGACY_FREE_PAGES_NOTICE: i64 = 2_560;
/// A smaller WAL file is left to SQLite's own checkpoints.
const WAL_FLOOR_BYTES: u64 = 1024 * 1024;
/// A WAL file larger than this after a passive checkpoint is cut.
const WAL_STEADY_BYTES: u64 = JOURNAL_SIZE_LIMIT_BYTES as u64;
/// A WAL file this large is cut at once and reported.
const WAL_CEILING_BYTES: u64 = 32 * 1024 * 1024;
/// Passes in a row that a reader may hold back the WAL before the pass waits for it.
const PINNED_PASSES_LIMIT: u32 = 3;
/// Time limit for the integrity check that each store gets once per daemon run.
const QUICK_CHECK_BUDGET: Duration = Duration::from_millis(150);

/// What a pass did about the WAL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkpoint {
    /// Not a WAL database.
    NoWal,
    /// The WAL file is under the floor. Nothing was done.
    Small,
    /// Every frame is in the database file, so the next writer reuses the WAL.
    Passive,
    /// A reader still needs some frames.
    Pinned,
    /// Waited for readers. The next writer starts at the beginning of the WAL.
    Restarted,
    /// The WAL file is empty.
    Truncated,
    /// A reader or writer did not finish within the wait.
    Busy,
}

/// What this process remembers about a database between passes.
#[derive(Default)]
struct StoreState {
    integrity_checked: bool,
    pinned_passes: u32,
    legacy_noted: bool,
    /// The WAL may hold deleted data, so the next pass cuts it whatever its size.
    truncate_pending: bool,
}

fn with_state<T>(path: &Path, f: impl FnOnce(&mut StoreState) -> T) -> T {
    static STATES: Mutex<BTreeMap<PathBuf, StoreState>> = Mutex::new(BTreeMap::new());
    let mut states = STATES.lock().unwrap_or_else(|e| e.into_inner());
    f(states.entry(path.to_owned()).or_default())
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

fn hint_for(code: std::ffi::c_int) -> &'static str {
    let err = rusqlite::Error::SqliteFailure(ffi::Error::new(code), None);
    crate::user_facing_errors::database_error(&err)
}

fn cannot_open_hint() -> &'static str {
    hint_for(ffi::SQLITE_CANTOPEN)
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
    let mut conn = match opener(&path, flags) {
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
    match first_visit_check(&mut conn, &path) {
        Ok(Health::Damaged) => {
            let probe = conn.pragma_query_value(None, "schema_version", |r| r.get::<_, i64>(0));
            let not_a_database = probe.is_err_and(|e| {
                e.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase)
            });
            return StoreOutcome::Failed {
                hint: hint_for(if not_a_database { ffi::SQLITE_NOTADB } else { ffi::SQLITE_CORRUPT }),
            };
        }
        Ok(Health::Healthy | Health::Unchecked) => {}
        Err(err) => {
            return StoreOutcome::Failed {
                hint: crate::user_facing_errors::database_error(&err),
            };
        }
    }
    match maintain(&conn) {
        Ok(cp) => StoreOutcome::Maintained(cp),
        Err(err) => StoreOutcome::Failed {
            hint: crate::user_facing_errors::database_error(&err),
        },
    }
}

/// Check each database once per daemon run. A damaged one is checked again on every
/// pass and is not written to until it is repaired.
fn first_visit_check(conn: &mut Connection, path: &Path) -> Result<Health> {
    if with_state(path, |state| state.integrity_checked) {
        return Ok(Health::Healthy);
    }
    let health = coach_sqlite::quick_check(conn, QUICK_CHECK_BUDGET)?;
    if health == Health::Unchecked {
        eprintln!(
            "db-maintenance: {} is too large to check within {} ms. Its integrity is unknown.",
            path.display(),
            QUICK_CHECK_BUDGET.as_millis()
        );
    }
    with_state(path, |state| state.integrity_checked = health != Health::Damaged);
    Ok(health)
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

/// [`maintain_canonical_stores`], plus the local trace store and the indexes and lessons
/// that the indexer and Coach keep in `fw_dir`. Missing databases are skipped.
pub fn maintain_runtime_stores(state_dir: &Path, fw_dir: Option<&Path>) -> Vec<StoreReport> {
    const SYMBOLS: &str = "index/symbols.sqlite3";
    const VECTORS: &str = "index/vectors";
    let mut reports = maintain_canonical_stores(state_dir);
    let mut add = |id, rel_path, outcome| reports.push(StoreReport { id, rel_path, outcome });
    let file = |dir: &Path, rel: &str| maintain_with_opener(dir, rel, coach_sqlite::open);
    add("telemetry", "telemetry.sqlite", file(state_dir, "telemetry.sqlite"));
    add("symbols", SYMBOLS, file(state_dir, SYMBOLS));
    let Some(fw_dir) = fw_dir.filter(|dir| *dir != state_dir) else {
        return reports;
    };
    add("symbols", SYMBOLS, file(fw_dir, SYMBOLS));
    add("docs", "index/docs.sqlite3", crate::project_memory::maintain_store(fw_dir));
    for rel in ["lessons/lessons.sqlite3", "lessons.sqlite3"] {
        add("lessons", rel, file(fw_dir, rel));
    }
    for (path, _, _) in crate::rag_collections::shard_files(&fw_dir.join(VECTORS)) {
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) {
            add("vectors", VECTORS, file(dir, name));
        }
    }
    reports
}

struct InFlightGuard(Arc<AtomicBool>);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Non-blocking periodic trigger for [`maintain_runtime_stores`] used by the
/// primary daemon loop.
pub struct DbMaintenanceTicker {
    state_dir: PathBuf,
    fw_dir: Option<PathBuf>,
    interval: Duration,
    next_due: Mutex<Instant>,
    in_flight: Arc<AtomicBool>,
}

impl DbMaintenanceTicker {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            fw_dir: crate::runtime::paths::default_runtime_fw_dir(),
            next_due: Mutex::new(Instant::now() + STARTUP_DELAY),
            ..Self::with_interval(state_dir, DEFAULT_MAINTENANCE_INTERVAL)
        }
    }

    /// Covers only the stores under `state_dir`.
    pub fn with_interval(state_dir: PathBuf, interval: Duration) -> Self {
        Self {
            state_dir,
            fw_dir: None,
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
        let (dir, fw_dir) = (self.state_dir.clone(), self.fw_dir.clone());
        let flag = Arc::clone(&self.in_flight);
        let spawned = thread::Builder::new()
            .name("db-maintenance".into())
            .spawn(move || {
                let _guard = (InFlightGuard(flag), permit);
                for report in maintain_runtime_stores(&dir, fw_dir.as_deref()) {
                    let hint = match report.outcome {
                        StoreOutcome::Failed { hint } => hint,
                        StoreOutcome::Maintained(Checkpoint::Busy) => "a reader or writer kept the WAL in use",
                        _ => continue,
                    };
                    eprintln!("db-maintenance [{}]: {hint}", report.id);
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
pub fn maintain(conn: &Connection) -> Result<Checkpoint> {
    if !conn.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    conn.pragma_update(Some("main"), "journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES)?;
    reclaim(conn)?;
    checkpoint(conn)
}

/// Return up to [`RECLAIM_PAGES_PER_PASS`] free pages to the file system. A database
/// created without incremental auto-vacuum cannot do this. Only a full `VACUUM` would
/// change that, and it can renumber rows that other tables point to, so none is run.
fn reclaim(conn: &Connection) -> Result<()> {
    const INCREMENTAL: i64 = 2;
    let number = |name| conn.pragma_query_value(Some("main"), name, |row| row.get::<_, i64>(0));
    let (mode, free) = (number("auto_vacuum")?, number("freelist_count")?);
    if mode != INCREMENTAL {
        let path = Path::new(conn.path().unwrap_or_default());
        if free >= LEGACY_FREE_PAGES_NOTICE
            && !with_state(path, |state| std::mem::replace(&mut state.legacy_noted, true))
        {
            eprintln!(
                "db-maintenance: {} has {free} free pages. It predates incremental vacuum, \
                 so only a manual VACUUM can shrink it.",
                path.display()
            );
        }
        return Ok(());
    }
    if free < RECLAIM_PAGES_PER_PASS {
        return Ok(());
    }
    let run = || {
        // Consume every row: SQLite advances incremental vacuum as the VM is stepped.
        let sql = format!("PRAGMA main.incremental_vacuum({RECLAIM_PAGES_PER_PASS})");
        let mut vacuum = conn.prepare(&sql)?;
        let mut rows = vacuum.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    };
    // A busy store keeps its free pages until the next pass.
    run().or_else(|e| if coach_sqlite::is_busy(&e) { Ok(()) } else { Err(e) })
}

/// Run one checkpoint. `true` when it did everything its mode promises.
fn run_checkpoint(conn: &Connection, mode: &str) -> Result<bool> {
    conn.query_row(&format!("PRAGMA main.wal_checkpoint({mode})"), [], |row| {
        let (busy, frames, copied): (bool, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
        Ok(!busy && frames == copied)
    })
}

/// Cut the WAL to zero bytes. If that fails while the cut is `owed`, it stays pending.
fn truncate_wal(conn: &Connection, path: &Path, owed: bool) -> Result<bool> {
    // Cleared first, so a delete that is blocked while this runs is not forgotten.
    let owed = with_state(path, |state| std::mem::take(&mut state.truncate_pending)) || owed;
    let done = run_checkpoint(conn, "TRUNCATE");
    if owed && !matches!(done, Ok(true)) {
        with_state(path, |state| state.truncate_pending = true);
    }
    done
}

/// Remove deleted data from the WAL now, or have the next pass do it if a reader or
/// writer is in the way. Waits no longer than a pass does, so other writers do not fail.
pub(crate) fn truncate_wal_or_defer(conn: &Connection) {
    let path = Path::new(conn.path().unwrap_or_default());
    let run = || {
        let busy_ms: i64 = conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
        conn.busy_timeout(MAINTENANCE_BUSY_TIMEOUT)?;
        let done = truncate_wal(conn, path, true);
        conn.pragma_update(None, "busy_timeout", busy_ms)?;
        done
    };
    if run().is_err() {
        with_state(path, |state| state.truncate_pending = true);
    }
}

#[cfg(test)]
pub(crate) fn truncate_pending(conn: &Connection) -> bool {
    with_state(Path::new(conn.path().unwrap()), |state| state.truncate_pending)
}

fn checkpoint(conn: &Connection) -> Result<Checkpoint> {
    let mode: String = conn.pragma_query_value(Some("main"), "journal_mode", |row| row.get(0))?;
    let Some(path) = conn.path().map(Path::new).filter(|_| mode == "wal") else {
        return Ok(Checkpoint::NoWal);
    };
    let wal = sidecar_path(path, "-wal");
    let set_pinned = |passes| with_state(path, |state| state.pinned_passes = passes);
    let cut = || {
        if !truncate_wal(conn, path, false)? {
            return Ok(Checkpoint::Busy);
        }
        set_pinned(0);
        Ok(Checkpoint::Truncated)
    };

    let before = std::fs::metadata(&wal).map_or(0, |meta| meta.len());
    if with_state(path, |state| state.truncate_pending) {
        return cut();
    }
    if before < WAL_FLOOR_BYTES {
        set_pinned(0);
        return Ok(Checkpoint::Small);
    }
    let copied = run_checkpoint(conn, "PASSIVE")?;
    let pinned = if copied { 0 } else { with_state(path, |state| state.pinned_passes) + 1 };
    set_pinned(pinned);
    if before <= WAL_STEADY_BYTES {
        if pinned < PINNED_PASSES_LIMIT {
            return Ok(if copied { Checkpoint::Passive } else { Checkpoint::Pinned });
        }
        if !run_checkpoint(conn, "RESTART")? {
            return Ok(Checkpoint::Busy);
        }
        set_pinned(0);
        return Ok(Checkpoint::Restarted);
    }
    if before >= WAL_CEILING_BYTES {
        eprintln!(
            "db-maintenance: the WAL of {} reached {} MiB. Cutting it now.",
            path.display(),
            before / (1024 * 1024)
        );
    }
    cut()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn pragma(conn: &Connection, name: &str) -> i64 {
        conn.pragma_query_value(None, name, |row| row.get(0))
            .unwrap()
    }

    /// Grow the WAL by about `mib` in one commit, with automatic checkpoints off.
    fn grow_wal(db: &Connection, mib: i64) {
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE IF NOT EXISTS bulk(x);",
        )
        .unwrap();
        if mib == 0 {
            return;
        }
        db.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
             INSERT INTO bulk SELECT zeroblob(1048576) FROM n",
            [mib],
        )
        .unwrap();
    }

    fn wal_len(path: &Path) -> u64 {
        std::fs::metadata(sidecar_path(path, "-wal")).unwrap().len()
    }

    #[test]
    fn wal_size_decides_how_far_a_pass_escalates() {
        let dir = crate::storage::tests::TempDir::new("orbis-dbm-tiers");
        let run = |name: &str, mib| {
            let path = dir.path().join(name);
            let db = Connection::open(&path).unwrap();
            grow_wal(&db, mib);
            let before = wal_len(&path);
            (before, maintain(&db).unwrap(), wal_len(&path))
        };
        let (_, small, _) = run("small.sqlite3", 0);
        assert_eq!(small, Checkpoint::Small);
        let (_, normal, _) = run("normal.sqlite3", 4);
        assert_eq!(normal, Checkpoint::Passive);
        let (before, over, after) = run("over.sqlite3", 18);
        assert!(before > WAL_STEADY_BYTES && before < WAL_CEILING_BYTES);
        assert_eq!((over, after), (Checkpoint::Truncated, 0));
        let (before, huge, after) = run("huge.sqlite3", 33);
        assert!(before >= WAL_CEILING_BYTES);
        assert_eq!((huge, after), (Checkpoint::Truncated, 0));
    }

    /// Sustained writes with a pass between batches, as the ticker does.
    #[test]
    fn repeated_writes_keep_the_wal_file_bounded() {
        let dir = crate::storage::tests::TempDir::new("orbis-dbm-steady");
        let path = dir.path().join("steady.sqlite3");
        let db = Connection::open(&path).unwrap();
        for _ in 0..6 {
            grow_wal(&db, 7);
            assert!(wal_len(&path) < WAL_CEILING_BYTES);
            maintain(&db).unwrap();
            assert!(wal_len(&path) <= WAL_STEADY_BYTES);
        }
    }

    #[test]
    fn a_lasting_reader_is_waited_for_only_after_several_passes() {
        let dir = crate::storage::tests::TempDir::new("orbis-dbm-pinned");
        let path = dir.path().join("pinned.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        grow_wal(&db, 1);
        let reader = Connection::open(&path).unwrap();
        reader.execute_batch("BEGIN; SELECT count(*) FROM bulk;").unwrap();
        grow_wal(&db, 1);
        for _ in 1..PINNED_PASSES_LIMIT {
            assert_eq!(maintain(&db).unwrap(), Checkpoint::Pinned);
        }
        assert_eq!(maintain(&db).unwrap(), Checkpoint::Busy);
        reader.execute_batch("COMMIT").unwrap();
        assert_eq!(maintain(&db).unwrap(), Checkpoint::Passive);
    }

    #[test]
    fn a_blocked_truncate_waits_briefly_and_restores_the_callers_timeout() {
        const CALLER_TIMEOUT: Duration = Duration::from_secs(30);
        let dir = crate::storage::tests::TempDir::new("orbis-dbm-defer");
        let path = dir.path().join("defer.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.busy_timeout(CALLER_TIMEOUT).unwrap();
        grow_wal(&db, 0);
        let reader = Connection::open(&path).unwrap();
        reader.execute_batch("BEGIN; SELECT count(*) FROM bulk;").unwrap();
        db.execute("INSERT INTO bulk VALUES(1)", []).unwrap();

        let started = Instant::now();
        truncate_wal_or_defer(&db);
        assert!(started.elapsed() < CALLER_TIMEOUT / 2);
        assert_eq!(pragma(&db, "busy_timeout"), CALLER_TIMEOUT.as_millis() as i64);
        assert!(truncate_pending(&db));

        reader.execute_batch("COMMIT").unwrap();
        truncate_wal_or_defer(&db);
        assert!(!truncate_pending(&db));
        assert_eq!(wal_len(&path), 0);
    }

    #[test]
    fn a_pass_shrinks_a_fragmented_file_and_checks_it_within_the_budget() {
        let dir = crate::storage::tests::TempDir::new("orbis-dbm-reclaim");
        let path = dir.path().join("telemetry.sqlite");
        let db = Connection::open(&path).unwrap();
        coach_sqlite::enable_wal(&db, Duration::ZERO).unwrap();
        grow_wal(&db, 4);
        db.execute_batch("CREATE TABLE keep(x); INSERT INTO keep VALUES(1); DELETE FROM bulk;")
            .unwrap();
        let (free, pages) = (pragma(&db, "freelist_count"), pragma(&db, "page_count"));
        assert!(free > RECLAIM_PAGES_PER_PASS);

        let mut check = Connection::open(&path).unwrap();
        let started = Instant::now();
        assert_eq!(first_visit_check(&mut check, &path).unwrap(), Health::Healthy);
        assert!(started.elapsed() < QUICK_CHECK_BUDGET);

        let reports = maintain_runtime_stores(dir.path(), None);
        let telemetry = reports.iter().find(|r| r.id == "telemetry").unwrap();
        assert!(matches!(telemetry.outcome, StoreOutcome::Maintained(_)));
        assert_eq!(free - pragma(&db, "freelist_count"), RECLAIM_PAGES_PER_PASS);
        assert!(pragma(&db, "page_count") < pages);
        let kept = check.query_row("SELECT x FROM keep", [], |r| r.get::<_, i64>(0));
        assert_eq!(kept.unwrap(), 1);
    }

    #[test]
    fn a_damaged_store_is_reported_and_not_written_to() {
        let dir = crate::storage::tests::TempDir::new("orbis-dbm-damaged");
        let path = dir.path().join("telemetry.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE t(x);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<200)
             INSERT INTO t SELECT randomblob(2000) FROM n;",
        )
        .unwrap();
        drop(db);
        let mut bytes = std::fs::read(&path).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle..middle + 8192].fill(0xA5);
        std::fs::write(&path, &bytes).unwrap();
        for _ in 0..2 {
            let reports = maintain_runtime_stores(dir.path(), None);
            let telemetry = reports.iter().find(|r| r.id == "telemetry").unwrap();
            let StoreOutcome::Failed { hint } = telemetry.outcome else {
                panic!("damage was not reported: {telemetry:?}");
            };
            assert!(hint.contains("SQLITE_CORRUPT"), "unexpected hint: {hint}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn runtime_pass_covers_the_index_and_lesson_stores() {
        let state = crate::storage::tests::TempDir::new("orbis-dbm-state");
        let fw = crate::storage::tests::TempDir::new("orbis-dbm-fw");
        std::fs::create_dir_all(fw.path().join("index/vectors")).unwrap();
        std::fs::create_dir_all(fw.path().join("lessons")).unwrap();
        for rel in [
            "index/symbols.sqlite3",
            "index/docs.sqlite3",
            "index/vectors/symbols.vectors.sqlite3",
            "lessons/lessons.sqlite3",
        ] {
            let db = Connection::open(fw.path().join(rel)).unwrap();
            db.execute_batch(
                "CREATE TABLE vectors(scope TEXT, digest TEXT, vec BLOB, scale REAL);",
            )
            .unwrap();
        }
        let reports = maintain_runtime_stores(state.path(), Some(fw.path()));
        for id in ["symbols", "docs", "vectors", "lessons"] {
            assert!(
                reports
                    .iter()
                    .any(|r| r.id == id && r.outcome == StoreOutcome::Maintained(Checkpoint::NoWal)),
                "{id} was not maintained: {reports:?}"
            );
        }
    }

    #[test]
    fn incremental_pass_is_bounded_and_preserves_live_rows() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA page_size=1024; PRAGMA auto_vacuum=INCREMENTAL;
            CREATE TABLE keep(value); INSERT INTO keep VALUES('retained');
            CREATE TABLE waste(value); INSERT INTO waste VALUES(zeroblob(2097152)); DROP TABLE waste;").unwrap();
        let before = pragma(&db, "freelist_count");
        assert!(before > RECLAIM_PAGES_PER_PASS);
        assert_eq!(maintain(&db).unwrap(), Checkpoint::NoWal);
        let freed = before - pragma(&db, "freelist_count");
        assert_eq!(freed, RECLAIM_PAGES_PER_PASS);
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
        grow_wal(&db, 18);
        let wal = path.with_extension("sqlite-wal");
        assert_eq!(maintain(&db).unwrap(), Checkpoint::Busy);
        assert!(std::fs::metadata(&wal).unwrap().len() > WAL_STEADY_BYTES);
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
    fn canonical_store_pass_skips_missing_and_checkpoints_existing_wal() {
        let dir = std::env::temp_dir()
            .join(format!("orbis-dbm-stores-{:x}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let turns_path = dir.join("prompt-turns.sqlite3");
        let db = Connection::open(&turns_path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);",
        )
        .unwrap();
        grow_wal(&db, 2);

        let reports = maintain_canonical_stores(&dir);
        let turns = reports.iter().find(|r| r.id == "prompt_turns").unwrap();
        assert_eq!(turns.outcome, StoreOutcome::Maintained(Checkpoint::Passive));
        drop(db);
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
        grow_wal(&db, 18);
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
        for _ in 0..500 {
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
