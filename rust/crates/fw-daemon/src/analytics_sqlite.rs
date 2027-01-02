//! Local-first fleet analytics store (`analytics.sqlite3`) with `STRICT, WITHOUT ROWID`
//! `5m`/`1h`/`1d` rollups, 6 anti-vanity KPIs, and non-blocking fail-open emission.
#![forbid(unsafe_code)]

pub use crate::ports::scorecard::{
    BreakdownRow, DataCompleteness, FleetKpis, FleetScorecard, GroupBy, QuantileSummary,
    ScorecardQuery,
};
use crate::storage::{ensure_dir_no_reparse, regular_exists_no_follow, verify_dir_no_reparse};
use crate::{sqlite_pool, store_migration::verify_schema_version};
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate};
use fw_core::{
    quantile_sketch::{QuantileSketch, SketchScale},
    redact::scrub_for_export_cow,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, RwLock, atomic::{AtomicBool, Ordering}, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const ANALYTICS_DB_REL: &str = "analytics.sqlite3";
pub const BUCKET_5M_MS: i64 = 300_000;
pub const BUCKET_1H_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 86_400_000;
pub const RETENTION_5M_MS: i64 = 7 * DAY_MS;
pub const RETENTION_1H_MS: i64 = 30 * DAY_MS;
pub const RETENTION_FACTS_DAYS: i64 = 90;
pub const RETENTION_1D_DAYS: i64 = 365;
const WRITER_BUSY_TIMEOUT_MS: u64 = 50;
const READER_DEADLINE_MS: u64 = 200;
const EMITTER_CHANNEL_CAPACITY: usize = 512;
const MAX_WRITE_BATCH: usize = 128;
const MAX_DIM_CACHE_ENTRIES: usize = 2_048;
const MAX_DIM_LABEL_BYTES: usize = 128;
pub(crate) const HOST_SAMPLE_INTERVAL_SECS: i64 = 5;

const SCHEMA_VERSION: i64 = 2;
const BUSY: Duration = Duration::from_millis(WRITER_BUSY_TIMEOUT_MS);
const PRAGMAS_RW: &str = "PRAGMA mmap_size=0; PRAGMA wal_autocheckpoint=1000; PRAGMA foreign_keys=OFF;";
const PRAGMAS_RO: &str = "PRAGMA mmap_size=0; PRAGMA query_only=ON;";

fn configure(conn: &Connection) -> rusqlite::Result<()> {
    sqlite_pool::configure_connection(conn, BUSY, sqlite_pool::Durability::Relaxed, SCHEMA_VERSION)
}

mod schema;
use schema::SCHEMA;

pub(crate) const METRICS: usize = 21;
pub(crate) const INCOMPLETE_COST: usize = 17;
pub(crate) const MISSING_REWORK: usize = 18;
pub(crate) const MISSING_FLAKES: usize = 19;
pub(crate) const MISSING_DELAY: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyticsError { InvalidPath, InvalidInput, StoreUnavailable }
impl From<rusqlite::Error> for AnalyticsError {
    fn from(_: rusqlite::Error) -> Self { Self::StoreUnavailable }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum DimKind { Repo = 1, Provider = 2, Model = 3, TaskClass = 4, Node = 5, Wave = 6 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum OpKind { Dispatch = 1, ModelCall = 2, CiJob = 3, Review = 4, HostSample = 5 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum ReviewVerdict { Recorded = 0, Accept = 1, Revise = 2 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum PrOutcomeKind { Merged = 1, ClosedUnmerged = 2 }

#[derive(Debug, Clone)]
pub struct OpMetricFact {
    /// Stable pull request and head identity for deduplicating CI results.
    pub ci_run: Option<(u64, String)>,
    pub ts_ms: i64, pub op_kind: OpKind, pub provider: String, pub model: String,
    pub repo: String, pub task_class: String, pub node: String, pub duration_ms: u64,
    pub failed: bool, pub tokens_in: i64, pub tokens_cached: i64, pub tokens_write: i64,
    pub tokens_out: i64, pub cost_micro_usd: i64, pub cache_save_micro_usd: i64,
    pub priced_complete: bool,
}

#[derive(Debug, Clone)]
pub struct DailyUsageFact {
    pub day_utc: i32, pub repo: String, pub wave: String, pub provider: String,
    pub model: String, pub task_class: String, pub tokens_in: i64, pub tokens_cached: i64,
    pub tokens_write: i64, pub tokens_out: i64, pub tokens_reason: i64,
    pub cost_micro_usd: i64, pub cache_save_micro_usd: i64, pub unpriced_tokens: i64,
}

#[derive(Debug, Clone)]
pub struct ReviewOutcomeFact {
    pub review_id: String, pub ts_ms: i64, pub repo: String, pub wave: String,
    pub author_provider: String, pub author_model: String, pub author_family: String,
    pub reviewer_family: String, pub task_class: String, pub round_num: u32,
    pub coverage_complete: bool, pub verdict: ReviewVerdict, pub turnaround_min: u64,
}

#[derive(Debug, Clone)]
pub struct PrOutcomeFact {
    pub repo: String, pub pr_number: u64, pub wave: String, pub author_provider: String,
    pub author_model: String, pub task_class: String, pub outcome: PrOutcomeKind,
    pub opened_ms: Option<i64>, pub ready_ms: Option<i64>, pub first_review_ms: Option<i64>,
    pub closed_ms: i64, pub review_rounds: u32, pub first_pass_accept: bool,
    pub rework_commits_72h: Option<u32>, pub ci_runs_total: u32, pub ci_reruns_passed: Option<u32>,
    pub ci_flake_delay_ms: Option<u64>, pub repair_attempts: u32, pub tokens_processed: i64,
    pub cost_micro_usd: i64, pub cost_complete: bool,
}

#[derive(Debug, Clone)]
pub struct HostSampleFact {
    pub ts_ms: i64, pub node: String, pub ram_pct: f64, pub cpu_pct: f64,
    pub weight_bp: i64, pub heavy_jobs_cnt: i64, pub guard_breached: bool, pub peer_idle: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneStats {
    pub deleted_5m: usize, pub deleted_1h: usize, pub deleted_1d: usize,
    pub deleted_pr_outcomes: usize, pub deleted_review_outcomes: usize, pub deleted_host_1h: usize,
}

#[derive(Debug, Clone)]
pub enum AnalyticsEvent {
    OpMetric(OpMetricFact), DailyUsage(DailyUsageFact),
    ReviewOutcome(ReviewOutcomeFact), PrOutcome(PrOutcomeFact), HostSample(HostSampleFact),
}

enum EmitterCommand {
    Event(Box<AnalyticsEvent>),
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
    Shutdown,
}

/// Non-blocking, fail-open analytics emitter backed by a single background writer thread.
#[derive(Debug, Clone)]
pub struct AnalyticsEmitter {
    tx: Arc<mpsc::SyncSender<EmitterCommand>>,
    state_dir: PathBuf,
}

pub struct AnalyticsWorker {
    emitter: AnalyticsEmitter,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AnalyticsWorker {
    /// Reuse the daemon writer only for its own state directory. Standalone
    /// watchers (including tests) own an isolated writer.
    pub(crate) fn for_watcher(dir: &Path) -> Self {
        if let Some(slot) = GLOBAL_EMITTER.get()
            && let Ok(guard) = slot.read()
            && let Some(emitter) = guard.as_ref().filter(|e| e.state_dir == dir)
        {
            return Self { emitter: emitter.clone(), stop: Arc::default(), handle: None };
        }
        Self::spawn(dir.to_owned())
    }

    pub(crate) fn start_global(dir: &Path) -> impl Drop {
        struct Registration(AnalyticsWorker);
        impl Drop for Registration {
            fn drop(&mut self) {
                let slot = GLOBAL_EMITTER.get().expect("registered analytics emitter");
                let mut current = slot.write().unwrap_or_else(std::sync::PoisonError::into_inner);
                if current.as_ref().is_some_and(|e| Arc::ptr_eq(&e.tx, &self.0.emitter.tx)) {
                    *current = None;
                }
            }
        }
        let worker = Self::spawn(dir.to_owned());
        register_global_emitter(Some(worker.emitter()));
        Registration(worker)
    }

    pub fn spawn(state_dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::sync_channel::<EmitterCommand>(EMITTER_CHANNEL_CAPACITY);
        let emitter = AnalyticsEmitter { tx: Arc::new(tx), state_dir: state_dir.clone() };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let store = AnalyticsStore::for_state_dir(&state_dir);
        let handle = thread::Builder::new().name("fw-analytics-writer".into()).spawn(move || {
            let mut writer = WriterState::default();
            let mut batch: Vec<Box<AnalyticsEvent>> = Vec::with_capacity(MAX_WRITE_BATCH);
            let mut shutdown = false;
            while !stop_flag.load(Ordering::Acquire) {
                batch.clear();
                #[cfg(test)]
                let mut flush_acks: Vec<mpsc::SyncSender<()>> = Vec::new();
                match rx.recv() {
                    Ok(EmitterCommand::Event(ev)) => batch.push(ev),
                    #[cfg(test)]
                    Ok(EmitterCommand::Flush(ack)) => {
                        let _ = ack.send(());
                        continue;
                    }
                    Ok(EmitterCommand::Shutdown) | Err(_) => break,
                }
                while batch.len() < MAX_WRITE_BATCH {
                    match rx.try_recv() {
                        Ok(EmitterCommand::Event(ev)) => batch.push(ev),
                        #[cfg(test)]
                        Ok(EmitterCommand::Flush(ack)) => {
                            flush_acks.push(ack);
                            break;
                        }
                        Ok(EmitterCommand::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => {
                            shutdown = true;
                            break;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                    }
                }
                store.apply_batch_fail_open_on(&mut writer, &batch);
                #[cfg(test)]
                for ack in flush_acks {
                    let _ = ack.send(());
                }
                if shutdown {
                    break;
                }
            }
        }).ok();
        Self { emitter, stop, handle }
    }
    #[must_use]
    pub fn emitter(&self) -> AnalyticsEmitter { self.emitter.clone() }
}

impl Drop for AnalyticsWorker {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            // Drain accepted facts in FIFO order, with a bounded escape for a full queue.
            if self.emitter.tx.try_send(EmitterCommand::Shutdown).is_err() {
                self.stop.store(true, Ordering::Release);
                // The worker could have drained the queue and parked between
                // the full send and the stop flag. Wake it in that case. If
                // still full, the next receive already has work to wake it.
                let _ = self.emitter.tx.try_send(EmitterCommand::Shutdown);
            }
            let _ = h.join();
        }
    }
}

impl AnalyticsEmitter {
    /// Emit an analytics fact without blocking the caller; drops silently if full or closed.
    pub fn emit(&self, event: AnalyticsEvent) {
        let _ = self.tx.try_send(EmitterCommand::Event(Box::new(event)));
    }
    #[cfg(test)]
    pub(crate) fn disconnected_for_test() -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        drop(rx);
        Self { tx: Arc::new(tx), state_dir: PathBuf::new() }
    }
    #[cfg(test)]
    pub(crate) fn flush_for_test(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(EmitterCommand::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_secs(5));
        }
    }
}

static GLOBAL_EMITTER: OnceLock<RwLock<Option<AnalyticsEmitter>>> = OnceLock::new();
pub fn register_global_emitter(emitter: Option<AnalyticsEmitter>) {
    let slot = GLOBAL_EMITTER.get_or_init(|| RwLock::new(None));
    *slot.write().unwrap_or_else(std::sync::PoisonError::into_inner) = emitter;
}
pub fn try_emit_global(event: AnalyticsEvent) {
    if let Some(slot) = GLOBAL_EMITTER.get()
        && let Ok(guard) = slot.read()
        && let Some(emitter) = guard.as_ref()
    { emitter.emit(event); }
}

#[must_use]
pub fn day_utc_from_ms(ts_ms: i64) -> i32 {
    naive_date_to_yyyymmdd(DateTime::from_timestamp_millis(ts_ms.max(0)).unwrap_or(DateTime::UNIX_EPOCH).date_naive())
}
#[must_use]
pub fn naive_date_to_yyyymmdd(d: NaiveDate) -> i32 {
    d.year() * 10_000 + (d.month() as i32) * 100 + (d.day() as i32)
}
#[must_use]
pub fn yyyymmdd_to_naive_date(day: i32) -> Option<NaiveDate> {
    if !(19700101..=99991231).contains(&day) { return None; }
    NaiveDate::from_ymd_opt(day / 10_000, ((day / 100) % 100) as u32, (day % 100) as u32)
}
#[must_use]
pub fn shift_day(day: i32, delta_days: i64) -> Option<i32> {
    yyyymmdd_to_naive_date(day)?.checked_add_signed(ChronoDuration::days(delta_days)).map(naive_date_to_yyyymmdd)
}
#[must_use]
pub fn day_range_to_utc_ms(start_day: i32, end_day: i32) -> Option<(i64, i64)> {
    let s = yyyymmdd_to_naive_date(start_day)?.and_hms_opt(0, 0, 0)?;
    let e = yyyymmdd_to_naive_date(end_day)?.and_hms_milli_opt(23, 59, 59, 999)?;
    Some((s.and_utc().timestamp_millis(), e.and_utc().timestamp_millis()))
}

pub(crate) fn sanitize_dim_label(raw: &str) -> String {
    let clean: String = scrub_for_export_cow(raw.trim(), None).chars().filter(|c| !c.is_control())
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | ' ') { c } else { '_' })
        .take(MAX_DIM_LABEL_BYTES).collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() { "unknown".to_owned() } else { trimmed.to_owned() }
}

/// Canonical SQLite store for `<state_dir>/analytics.sqlite3`.
#[derive(Clone)]
pub struct AnalyticsStore {
    db_path: PathBuf,
    ro_conn: Arc<Mutex<Option<Connection>>>,
}
impl fmt::Debug for AnalyticsStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnalyticsStore").field("db_path", &self.db_path).finish()
    }
}

#[cfg(test)]
mod tests;

impl AnalyticsStore {
    #[must_use]
    pub fn for_state_dir(state_dir: &Path) -> Self {
        Self {
            db_path: state_dir.join(ANALYTICS_DB_REL),
            ro_conn: Arc::new(Mutex::new(None)),
        }
    }
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn validate_parent_and_sidecars(&self, create_parent: bool) -> Result<bool, AnalyticsError> {
        let raw = self.db_path.to_string_lossy();
        if raw.starts_with(r"\\") || raw.starts_with("//") {
            return Err(AnalyticsError::InvalidPath);
        }
        let parent = self.db_path.parent().ok_or(AnalyticsError::InvalidPath)?;
        if create_parent {
            ensure_dir_no_reparse(parent).map_err(|_| AnalyticsError::InvalidPath)?;
        } else {
            if !parent.exists() {
                return Ok(false);
            }
            verify_dir_no_reparse(parent).map_err(|_| AnalyticsError::InvalidPath)?;
        }
        let exists =
            regular_exists_no_follow(&self.db_path).map_err(|_| AnalyticsError::InvalidPath)?;
        for s in ["-wal", "-shm", "-journal"] {
            regular_exists_no_follow(&parent.join(format!("{ANALYTICS_DB_REL}{s}")))
                .map_err(|_| AnalyticsError::InvalidPath)?;
        }
        Ok(exists)
    }

    pub(crate) fn open_rw(&self) -> Result<Connection, AnalyticsError> {
        self.validate_parent_and_sidecars(true)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut conn = Connection::open_with_flags(&self.db_path, flags)?;
        configure(&conn)?;
        sqlite_pool::enable_wal(&conn, BUSY)?;
        conn.execute_batch(PRAGMAS_RW)?;
        let tx = sqlite_pool::write_transaction(&mut conn, SCHEMA_VERSION)?;
        tx.execute_batch(SCHEMA)?;
        schema::upgrade(&tx)?;
        tx.commit()?;
        Ok(conn)
    }

    pub(crate) fn with_ro<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, AnalyticsError>,
    ) -> Result<Option<T>, AnalyticsError> {
        let mut slot = self
            .ro_conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_none() {
            if !self.validate_parent_and_sidecars(false)? {
                return Ok(None);
            }
            let conn = Connection::open_with_flags(
                &self.db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            configure(&conn)?;
            conn.execute_batch(PRAGMAS_RO)?;
            *slot = Some(conn);
        }
        let conn = slot.as_mut().expect("ro connection initialized");
        let deadline = Instant::now() + Duration::from_millis(READER_DEADLINE_MS);
        let _ = conn.progress_handler(1000, Some(move || Instant::now() >= deadline));
        let res = (|| {
            let tx = conn.transaction()?;
            verify_schema_version(&tx, SCHEMA_VERSION).map_err(rusqlite::Error::from)?;
            f(&tx)
        })();
        let _ = conn.progress_handler(0, None::<fn() -> bool>);
        if res.is_err() {
            *slot = None;
        }
        res.map(Some)
    }
}

/// Bounded SQLite WAL/reclaim maintenance for `analytics.sqlite3`.
pub fn maintain_store(state_dir: &Path) -> crate::ports::maintenance::StoreOutcome {
    crate::ports::maintenance::maintain_with_opener(state_dir, ANALYTICS_DB_REL, |path, flags| {
        let conn = Connection::open_with_flags(path, flags)?;
        configure(&conn)?;
        Ok(conn)
    })
}

include!("analytics_sqlite/batch.rs");
include!("analytics_sqlite/store.rs");

#[cfg(test)]
mod connection_tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn shared_policy_preserves_short_deadline_and_fences_cached_readers() {
        let dir = TempDir::new("orbis-analytics-connection");
        let store = AnalyticsStore::for_state_dir(dir.path());
        let writer = store.open_rw().unwrap();
        let check = |c: &Connection| -> Result<(), AnalyticsError> {
            for (name, expected) in [("synchronous", 1), ("busy_timeout", 50),
                ("mmap_size", 0), ("trusted_schema", 0), ("cache_size", -1024)] {
                assert_eq!(c.pragma_query_value(None, name, |r| r.get::<_, i64>(0))?, expected);
            }
            Ok(())
        };
        check(&writer).unwrap();
        store.with_ro(check).unwrap().unwrap();
        writer.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        assert!(store.with_ro(check).is_err());
        assert!(store.open_rw().is_err());
        assert!(matches!(maintain_store(dir.path()), crate::ports::maintenance::StoreOutcome::Failed { .. }));
    }

    #[test]
    fn future_analytics_is_rejected_before_wal_and_ddl() {
        let dir = TempDir::new("orbis-analytics-future");
        let store = AnalyticsStore::for_state_dir(dir.path());
        let db = Connection::open(store.db_path()).unwrap();
        db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA user_version=8").unwrap();
        assert!(store.open_rw().is_err());
        assert!(!db.table_exists(None, "dim_dict").unwrap());
        assert_eq!(db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0)).unwrap(), "delete");
        assert_eq!(db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), 8);
    }
}
