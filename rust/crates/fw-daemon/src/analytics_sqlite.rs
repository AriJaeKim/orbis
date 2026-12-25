//! Local-first fleet analytics store (`analytics.sqlite3`) with `STRICT, WITHOUT ROWID`
//! `5m`/`1h`/`1d` rollups, 6 anti-vanity KPIs, and non-blocking fail-open emission.
#![forbid(unsafe_code)]

pub use crate::analytics_routes::{
    BreakdownRow, DataCompleteness, FleetKpis, FleetScorecard, GroupBy, QuantileSummary,
    ScorecardQuery,
};
use crate::storage::{ensure_dir_no_reparse, regular_exists_no_follow, verify_dir_no_reparse};
use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate};
use fw_core::{
    quantile_sketch::{QuantileSketch, SketchScale},
    redact::scrub_for_export_cow,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params};
use std::{
    collections::HashMap,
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
const MAX_DIM_LABEL_BYTES: usize = 128;
pub(crate) const HOST_SAMPLE_INTERVAL_SECS: i64 = 5;

const PRAGMAS_RW: &str = "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;
PRAGMA cache_size=-1024; PRAGMA soft_heap_limit=3145728; PRAGMA mmap_size=0;
PRAGMA wal_autocheckpoint=256; PRAGMA foreign_keys=OFF;";

const PRAGMAS_RO: &str = "PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;
PRAGMA cache_size=-1024; PRAGMA soft_heap_limit=3145728; PRAGMA mmap_size=0;";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS dim_dict (kind INTEGER NOT NULL CHECK(kind IN (1,2,3,4,5,6)),
 id INTEGER NOT NULL, label TEXT NOT NULL CHECK(length(label)<=128), PRIMARY KEY(kind,id)) WITHOUT ROWID, STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS dim_dict_label ON dim_dict(kind,label);
CREATE TABLE IF NOT EXISTS rollup_watermark (tier TEXT PRIMARY KEY CHECK(tier IN ('5m','1h','1d')),
 last_bucket_ms INTEGER NOT NULL CHECK(last_bucket_ms>=0)) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS rollup_5m (bucket_ms INTEGER NOT NULL, op_kind INTEGER NOT NULL,
 provider_id INTEGER NOT NULL, model_id INTEGER NOT NULL, node_id INTEGER NOT NULL,
 sample_count INTEGER NOT NULL, error_count INTEGER NOT NULL, sum_ms INTEGER NOT NULL,
 max_ms INTEGER NOT NULL, tokens_in INTEGER NOT NULL, tokens_cached INTEGER NOT NULL,
 tokens_write INTEGER NOT NULL, tokens_out INTEGER NOT NULL, cost_micro_usd INTEGER NOT NULL,
 priced_complete INTEGER NOT NULL CHECK(priced_complete IN (0,1)), hist_blob BLOB NOT NULL,
 PRIMARY KEY(bucket_ms,op_kind,provider_id,model_id,node_id)) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS rollup_1h (bucket_ms INTEGER NOT NULL, op_kind INTEGER NOT NULL,
 provider_id INTEGER NOT NULL, model_id INTEGER NOT NULL, repo_id INTEGER NOT NULL,
 task_class_id INTEGER NOT NULL, node_id INTEGER NOT NULL, sample_count INTEGER NOT NULL,
 error_count INTEGER NOT NULL, sum_ms INTEGER NOT NULL, max_ms INTEGER NOT NULL,
 tokens_in INTEGER NOT NULL, tokens_cached INTEGER NOT NULL, tokens_write INTEGER NOT NULL,
 tokens_out INTEGER NOT NULL, cost_micro_usd INTEGER NOT NULL, cache_save_micro_usd INTEGER NOT NULL,
 priced_complete INTEGER NOT NULL CHECK(priced_complete IN (0,1)), hist_blob BLOB NOT NULL,
 PRIMARY KEY(bucket_ms,op_kind,provider_id,model_id,repo_id,task_class_id,node_id)) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS rollup_1h_model_time ON rollup_1h(model_id,bucket_ms,sample_count,error_count,cost_micro_usd);
CREATE TABLE IF NOT EXISTS rollup_1d (day_utc INTEGER NOT NULL, repo_id INTEGER NOT NULL,
 wave_id INTEGER NOT NULL, provider_id INTEGER NOT NULL, model_id INTEGER NOT NULL,
 task_class_id INTEGER NOT NULL, pr_merged INTEGER NOT NULL, pr_abandoned INTEGER NOT NULL,
 tokens_in INTEGER NOT NULL, tokens_cached INTEGER NOT NULL, tokens_write INTEGER NOT NULL,
 tokens_out INTEGER NOT NULL, tokens_reason INTEGER NOT NULL, cost_micro_usd INTEGER NOT NULL,
 cache_save_micro_usd INTEGER NOT NULL, unpriced_tokens INTEGER NOT NULL, reviews_total INTEGER NOT NULL,
 reviews_first_accept INTEGER NOT NULL, reviews_revise INTEGER NOT NULL, rework_commits_72h INTEGER NOT NULL,
 ci_runs_total INTEGER NOT NULL, ci_rerun_pass_same_sha INTEGER NOT NULL, ci_flake_delay_ms INTEGER NOT NULL,
 ci_flake_hist_blob BLOB NOT NULL, cycle_hist_blob BLOB NOT NULL, review_hist_blob BLOB NOT NULL,
 PRIMARY KEY(day_utc,repo_id,wave_id,provider_id,model_id,task_class_id)) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS pr_outcomes (repo_id INTEGER NOT NULL, pr_number INTEGER NOT NULL,
 day_utc INTEGER NOT NULL, wave_id INTEGER NOT NULL, author_provider_id INTEGER NOT NULL,
 author_model_id INTEGER NOT NULL, task_class_id INTEGER NOT NULL, outcome INTEGER NOT NULL CHECK(outcome IN (1,2)),
 opened_ms INTEGER NOT NULL, ready_ms INTEGER, first_review_ms INTEGER, closed_ms INTEGER NOT NULL,
 review_rounds INTEGER NOT NULL, first_pass_accept INTEGER NOT NULL CHECK(first_pass_accept IN (0,1)),
 rework_commits_72h INTEGER NOT NULL DEFAULT 0, ci_runs_total INTEGER NOT NULL,
 ci_reruns_passed INTEGER NOT NULL, ci_flake_delay_ms INTEGER NOT NULL, repair_attempts INTEGER NOT NULL,
 tokens_processed INTEGER NOT NULL, cost_micro_usd INTEGER NOT NULL,
 cost_complete INTEGER NOT NULL CHECK(cost_complete IN (0,1)), PRIMARY KEY(repo_id,pr_number)) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS pr_outcomes_day ON pr_outcomes(day_utc,outcome,author_model_id);
CREATE TABLE IF NOT EXISTS review_outcomes (review_id TEXT NOT NULL, day_utc INTEGER NOT NULL,
 repo_id INTEGER NOT NULL, author_model_id INTEGER NOT NULL, reviewer_family_id INTEGER NOT NULL,
 task_class_id INTEGER NOT NULL, round_num INTEGER NOT NULL,
 coverage_complete INTEGER NOT NULL CHECK(coverage_complete IN (0,1)),
 verdict INTEGER NOT NULL CHECK(verdict IN (0,1,2)), turnaround_min INTEGER NOT NULL,
 PRIMARY KEY(review_id)) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS review_outcomes_day ON review_outcomes(day_utc,reviewer_family_id,author_model_id);
CREATE TABLE IF NOT EXISTS host_balance_1h (hour_ms INTEGER NOT NULL, node_id INTEGER NOT NULL,
 samples INTEGER NOT NULL, sum_ram_bp INTEGER NOT NULL, sum_cpu_bp INTEGER NOT NULL,
 weight_bp INTEGER NOT NULL, heavy_jobs_cnt INTEGER NOT NULL, guard_breach_s INTEGER NOT NULL,
 peer_idle_s INTEGER NOT NULL, PRIMARY KEY(hour_ms,node_id)) WITHOUT ROWID, STRICT;";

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
    pub opened_ms: i64, pub ready_ms: Option<i64>, pub first_review_ms: Option<i64>,
    pub closed_ms: i64, pub review_rounds: u32, pub first_pass_accept: bool,
    pub rework_commits_72h: u32, pub ci_runs_total: u32, pub ci_reruns_passed: u32,
    pub ci_flake_delay_ms: u64, pub repair_attempts: u32, pub tokens_processed: i64,
    pub cost_micro_usd: i64, pub cost_complete: bool,
}

#[derive(Debug, Clone)]
pub struct HostSampleFact {
    pub ts_ms: i64, pub node: String, pub ram_pct: f64, pub cpu_pct: f64,
    pub weight_bp: i64, pub heavy_jobs_cnt: i64, pub guard_breached: bool, pub peer_idle: bool,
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
pub struct AnalyticsEmitter { tx: mpsc::SyncSender<EmitterCommand> }

pub struct AnalyticsWorker {
    emitter: AnalyticsEmitter,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AnalyticsWorker {
    pub fn spawn(state_dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::sync_channel::<EmitterCommand>(EMITTER_CHANNEL_CAPACITY);
        let emitter = AnalyticsEmitter { tx };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let store = AnalyticsStore::for_state_dir(&state_dir);
        let handle = thread::Builder::new().name("fw-analytics-writer".into()).spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(EmitterCommand::Event(ev)) => store.apply_event_fail_open(&ev),
                    #[cfg(test)]
                    Ok(EmitterCommand::Flush(ack)) => { let _ = ack.send(()); }
                    Ok(EmitterCommand::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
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
        self.stop.store(true, Ordering::Release);
        let _ = self.emitter.tx.try_send(EmitterCommand::Shutdown);
        if let Some(h) = self.handle.take() { let _ = h.join(); }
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
        Self { tx }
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

impl AnalyticsStore {
    #[must_use]
    pub fn for_state_dir(state_dir: &Path) -> Self {
        Self { db_path: state_dir.join(ANALYTICS_DB_REL), ro_conn: Arc::new(Mutex::new(None)) }
    }
    #[must_use]
    pub fn db_path(&self) -> &Path { &self.db_path }

    fn validate_parent_and_sidecars(&self, create_parent: bool) -> Result<bool, AnalyticsError> {
        let raw = self.db_path.to_string_lossy();
        if raw.starts_with(r"\\") || raw.starts_with("//") { return Err(AnalyticsError::InvalidPath); }
        let parent = self.db_path.parent().ok_or(AnalyticsError::InvalidPath)?;
        if create_parent {
            ensure_dir_no_reparse(parent).map_err(|_| AnalyticsError::InvalidPath)?;
        } else {
            if !parent.exists() { return Ok(false); }
            verify_dir_no_reparse(parent).map_err(|_| AnalyticsError::InvalidPath)?;
        }
        let exists = regular_exists_no_follow(&self.db_path).map_err(|_| AnalyticsError::InvalidPath)?;
        for s in ["-wal", "-shm", "-journal"] {
            regular_exists_no_follow(&parent.join(format!("{ANALYTICS_DB_REL}{s}")))
                .map_err(|_| AnalyticsError::InvalidPath)?;
        }
        Ok(exists)
    }

    pub(crate) fn open_rw(&self) -> Result<Connection, AnalyticsError> {
        self.validate_parent_and_sidecars(true)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let conn = Connection::open_with_flags(&self.db_path, flags)?;
        conn.busy_timeout(Duration::from_millis(WRITER_BUSY_TIMEOUT_MS))?;
        conn.execute_batch(PRAGMAS_RW)?;
        conn.execute_batch(SCHEMA)?;
        Ok(conn)
    }

    pub(crate) fn with_ro<T>(&self, f: impl FnOnce(&Connection) -> Result<T, AnalyticsError>) -> Result<Option<T>, AnalyticsError> {
        let mut slot = self.ro_conn.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_none() {
            if !self.validate_parent_and_sidecars(false)? { return Ok(None); }
            let conn = Connection::open_with_flags(&self.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
            conn.busy_timeout(Duration::from_millis(WRITER_BUSY_TIMEOUT_MS))?;
            conn.execute_batch(PRAGMAS_RO)?;
            *slot = Some(conn);
        }
        let conn = slot.as_mut().expect("ro connection initialized");
        let deadline = Instant::now() + Duration::from_millis(READER_DEADLINE_MS);
        let _ = conn.progress_handler(1000, Some(move || Instant::now() >= deadline));
        let res = f(conn);
        let _ = conn.progress_handler(0, None::<fn() -> bool>);
        if res.is_err() { *slot = None; }
        res.map(Some)
    }

    fn with_tx<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T, AnalyticsError>) -> Result<T, AnalyticsError> {
        let mut conn = self.open_rw()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let res = f(&tx)?;
        tx.commit()?;
        Ok(res)
    }

    fn apply_event_fail_open(&self, event: &AnalyticsEvent) {
        let _ = match event {
            AnalyticsEvent::OpMetric(f) => self.record_op_metric(f),
            AnalyticsEvent::DailyUsage(f) => self.record_daily_usage(f),
            AnalyticsEvent::ReviewOutcome(f) => self.record_review_outcome(f),
            AnalyticsEvent::PrOutcome(f) => self.record_pr_outcome(f),
            AnalyticsEvent::HostSample(f) => self.record_host_sample(f),
        };
    }

    pub fn quick_check(&self) -> Result<bool, AnalyticsError> {
        Ok(self.with_ro(|c| Ok(c.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))?.eq_ignore_ascii_case("ok")))?.unwrap_or(true))
    }

    pub fn record_op_metric(&self, f: &OpMetricFact) -> Result<(), AnalyticsError> {
        if f.ts_ms < 0 { return Err(AnalyticsError::InvalidInput); }
        self.with_tx(|tx| {
            let (prov, model, repo, task, node) = (
                intern_dim(tx, DimKind::Provider, &f.provider)?, intern_dim(tx, DimKind::Model, &f.model)?,
                intern_dim(tx, DimKind::Repo, &f.repo)?, intern_dim(tx, DimKind::TaskClass, &f.task_class)?,
                intern_dim(tx, DimKind::Node, &f.node)?,
            );
            let mut sk = QuantileSketch::with_scale(SketchScale::WideLatencyMs);
            sk.observe(f.duration_ms);
            let blob = sk.to_bytes();
            let (b5, b1h, op) = ((f.ts_ms / BUCKET_5M_MS) * BUCKET_5M_MS, (f.ts_ms / BUCKET_1H_MS) * BUCKET_1H_MS, f.op_kind as i64);
            let (err, prc, dur) = (i64::from(f.failed), i64::from(f.priced_complete), i64::try_from(f.duration_ms).unwrap_or(i64::MAX));
            let c5: Option<Vec<u8>> = tx.query_row(
                "SELECT hist_blob FROM rollup_5m WHERE bucket_ms=?1 AND op_kind=?2 AND provider_id=?3 AND model_id=?4 AND node_id=?5",
                params![b5, op, prov, model, node], |r| r.get(0),
            ).optional()?;
            tx.execute(
                "INSERT INTO rollup_5m VALUES (?1,?2,?3,?4,?5,1,?6,?7,?7,?8,?9,?10,?11,?12,?13,?14)
                 ON CONFLICT(bucket_ms,op_kind,provider_id,model_id,node_id) DO UPDATE SET
                 sample_count=sample_count+1, error_count=error_count+excluded.error_count, sum_ms=sum_ms+excluded.sum_ms,
                 max_ms=MAX(max_ms,excluded.max_ms), tokens_in=tokens_in+excluded.tokens_in, tokens_cached=tokens_cached+excluded.tokens_cached,
                 tokens_write=tokens_write+excluded.tokens_write, tokens_out=tokens_out+excluded.tokens_out,
                 cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd, priced_complete=MIN(priced_complete,excluded.priced_complete), hist_blob=?14",
                params![b5, op, prov, model, node, err, dur, f.tokens_in, f.tokens_cached, f.tokens_write,
                        f.tokens_out, f.cost_micro_usd, prc, merge_or_new(c5.as_deref(), &blob)],
            )?;
            let c1h: Option<Vec<u8>> = tx.query_row(
                "SELECT hist_blob FROM rollup_1h WHERE bucket_ms=?1 AND op_kind=?2 AND provider_id=?3 \
                 AND model_id=?4 AND repo_id=?5 AND task_class_id=?6 AND node_id=?7",
                params![b1h, op, prov, model, repo, task, node], |r| r.get(0),
            ).optional()?;
            tx.execute(
                "INSERT INTO rollup_1h VALUES (?1,?2,?3,?4,?5,?6,?7,1,?8,?9,?9,?10,?11,?12,?13,?14,?15,?16,?17)
                 ON CONFLICT(bucket_ms,op_kind,provider_id,model_id,repo_id,task_class_id,node_id) DO UPDATE SET
                 sample_count=sample_count+1, error_count=error_count+excluded.error_count, sum_ms=sum_ms+excluded.sum_ms,
                 max_ms=MAX(max_ms,excluded.max_ms), tokens_in=tokens_in+excluded.tokens_in, tokens_cached=tokens_cached+excluded.tokens_cached,
                 tokens_write=tokens_write+excluded.tokens_write, tokens_out=tokens_out+excluded.tokens_out,
                 cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd, cache_save_micro_usd=cache_save_micro_usd+excluded.cache_save_micro_usd,
                 priced_complete=MIN(priced_complete,excluded.priced_complete), hist_blob=?17",
                params![b1h, op, prov, model, repo, task, node, err, dur, f.tokens_in, f.tokens_cached,
                        f.tokens_write, f.tokens_out, f.cost_micro_usd, f.cache_save_micro_usd, prc,
                        merge_or_new(c1h.as_deref(), &blob)],
            )?;
            advance_watermark(tx, "5m", b5)?;
            advance_watermark(tx, "1h", b1h)
        })
    }

    pub fn record_daily_usage(&self, f: &DailyUsageFact) -> Result<(), AnalyticsError> {
        if yyyymmdd_to_naive_date(f.day_utc).is_none() { return Err(AnalyticsError::InvalidInput); }
        self.with_tx(|tx| {
            let d = intern_daily_dims(tx, &f.repo, &f.wave, &f.provider, &f.model, &f.task_class)?;
            let mut v = [0i64; 17];
            v[2] = f.tokens_in; v[3] = f.tokens_cached; v[4] = f.tokens_write; v[5] = f.tokens_out;
            v[6] = f.tokens_reason; v[7] = f.cost_micro_usd; v[8] = f.cache_save_micro_usd; v[9] = f.unpriced_tokens;
            upsert_rollup_1d(tx, f.day_utc, d, &v, None, None, None)
        })
    }

    pub fn record_review_outcome(&self, f: &ReviewOutcomeFact) -> Result<(), AnalyticsError> {
        if f.review_id.is_empty() || f.ts_ms < 0 { return Err(AnalyticsError::InvalidInput); }
        self.with_tx(|tx| {
            let day = day_utc_from_ms(f.ts_ms);
            let d = intern_daily_dims(tx, &f.repo, &f.wave, &f.author_provider, &f.author_model, &f.task_class)?;
            let rev_fam = intern_dim(tx, DimKind::Provider, &f.reviewer_family)?;
            let ins = tx.execute(
                "INSERT OR IGNORE INTO review_outcomes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![sanitize_dim_label(&f.review_id), day, d.0, d.3, rev_fam, d.4,
                        i64::from(f.round_num), i64::from(f.coverage_complete), f.verdict as i64,
                        i64::try_from(f.turnaround_min).unwrap_or(i64::MAX)],
            )?;
            if ins > 0 && f.verdict != ReviewVerdict::Recorded {
                let cross = !f.author_family.is_empty() && !f.reviewer_family.is_empty()
                    && !f.author_family.eq_ignore_ascii_case(&f.reviewer_family);
                let mut v = [0i64; 17];
                v[10] = i64::from(f.round_num == 1 && f.coverage_complete && cross);
                v[11] = i64::from(v[10] == 1 && f.verdict == ReviewVerdict::Accept);
                v[12] = i64::from(f.verdict == ReviewVerdict::Revise);
                let mut rsk = QuantileSketch::with_scale(SketchScale::CycleMinutes);
                rsk.observe(f.turnaround_min);
                upsert_rollup_1d(tx, day, d, &v, None, None, Some(&rsk.to_bytes()))?;
            }
            Ok(())
        })
    }

    pub fn record_pr_outcome(&self, f: &PrOutcomeFact) -> Result<(), AnalyticsError> {
        if f.pr_number == 0 || f.closed_ms < 0 || f.opened_ms < 0 { return Err(AnalyticsError::InvalidInput); }
        self.with_tx(|tx| {
            let day = day_utc_from_ms(f.closed_ms);
            let d = intern_daily_dims(tx, &f.repo, &f.wave, &f.author_provider, &f.author_model, &f.task_class)?;
            let ins = tx.execute(
                "INSERT OR IGNORE INTO pr_outcomes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
                params![d.0, f.pr_number as i64, day, d.1, d.2, d.3, d.4, f.outcome as i64, f.opened_ms, f.ready_ms,
                        f.first_review_ms, f.closed_ms, i64::from(f.review_rounds), i64::from(f.first_pass_accept),
                        i64::from(f.rework_commits_72h), i64::from(f.ci_runs_total), i64::from(f.ci_reruns_passed),
                        i64::try_from(f.ci_flake_delay_ms).unwrap_or(i64::MAX), i64::from(f.repair_attempts),
                        f.tokens_processed, f.cost_micro_usd, i64::from(f.cost_complete)],
            )?;
            if ins > 0 {
                let mut v = [0i64; 17];
                v[0] = i64::from(f.outcome == PrOutcomeKind::Merged);
                v[1] = i64::from(f.outcome == PrOutcomeKind::ClosedUnmerged);
                v[2] = f.tokens_processed; v[7] = f.cost_micro_usd;
                v[9] = if f.cost_complete { 0 } else { f.tokens_processed.max(0) };
                v[13] = i64::from(f.rework_commits_72h); v[14] = i64::from(f.ci_runs_total);
                v[15] = i64::from(f.ci_reruns_passed); v[16] = i64::try_from(f.ci_flake_delay_ms).unwrap_or(i64::MAX);
                let (mut flk, mut cyc, mut rev) = (
                    QuantileSketch::with_scale(SketchScale::WideLatencyMs),
                    QuantileSketch::with_scale(SketchScale::CycleMinutes),
                    QuantileSketch::with_scale(SketchScale::CycleMinutes),
                );
                if f.outcome == PrOutcomeKind::Merged && f.closed_ms >= f.opened_ms { cyc.observe(((f.closed_ms - f.opened_ms) / 60_000) as u64); }
                if f.ci_reruns_passed > 0 && f.ci_flake_delay_ms > 0 { flk.observe(f.ci_flake_delay_ms); }
                if let (Some(r), Some(fr)) = (f.ready_ms, f.first_review_ms) && fr >= r { rev.observe(((fr - r) / 60_000) as u64); }
                upsert_rollup_1d(tx, day, d, &v, Some(&flk.to_bytes()), Some(&cyc.to_bytes()), Some(&rev.to_bytes()))?;
            }
            Ok(())
        })
    }

    pub fn record_host_sample(&self, f: &HostSampleFact) -> Result<(), AnalyticsError> {
        if f.ts_ms < 0 || !f.ram_pct.is_finite() || !f.cpu_pct.is_finite() { return Err(AnalyticsError::InvalidInput); }
        self.with_tx(|tx| {
            let node = intern_dim(tx, DimKind::Node, &f.node)?;
            let hour_ms = (f.ts_ms / BUCKET_1H_MS) * BUCKET_1H_MS;
            let (ram_bp, cpu_bp) = ((f.ram_pct.clamp(0.0, 100.0) * 100.0).round() as i64, (f.cpu_pct.clamp(0.0, 100.0) * 100.0).round() as i64);
            let breach = if f.guard_breached { HOST_SAMPLE_INTERVAL_SECS } else { 0 };
            let idle = if f.guard_breached && f.peer_idle { HOST_SAMPLE_INTERVAL_SECS } else { 0 };
            tx.execute(
                "INSERT INTO host_balance_1h VALUES (?1,?2,1,?3,?4,?5,?6,?7,?8) ON CONFLICT(hour_ms,node_id) DO UPDATE SET
                 samples=samples+1, sum_ram_bp=sum_ram_bp+excluded.sum_ram_bp, sum_cpu_bp=sum_cpu_bp+excluded.sum_cpu_bp,
                 weight_bp=excluded.weight_bp, heavy_jobs_cnt=heavy_jobs_cnt+excluded.heavy_jobs_cnt,
                 guard_breach_s=guard_breach_s+excluded.guard_breach_s, peer_idle_s=peer_idle_s+excluded.peer_idle_s",
                params![hour_ms, node, ram_bp, cpu_bp, f.weight_bp.max(1), f.heavy_jobs_cnt.max(0), breach, idle],
            )?;
            advance_watermark(tx, "1h", hour_ms)
        })
    }

    pub fn prune_expired(&self, now_ms: i64) -> Result<PruneStats, AnalyticsError> {
        let now_ms = now_ms.max(0);
        let (c5, c1h, now_day) = (now_ms.saturating_sub(RETENTION_5M_MS), now_ms.saturating_sub(RETENTION_1H_MS), day_utc_from_ms(now_ms));
        let (cf, c1d) = (shift_day(now_day, -RETENTION_FACTS_DAYS).unwrap_or(0), shift_day(now_day, -RETENTION_1D_DAYS).unwrap_or(0));
        self.with_tx(|tx| {
            Ok(PruneStats {
                deleted_5m: tx.execute("DELETE FROM rollup_5m WHERE bucket_ms < ?1", [c5])?,
                deleted_1h: tx.execute("DELETE FROM rollup_1h WHERE bucket_ms < ?1", [c1h])?,
                deleted_host_1h: tx.execute("DELETE FROM host_balance_1h WHERE hour_ms < ?1", [c1h])?,
                deleted_pr_outcomes: tx.execute("DELETE FROM pr_outcomes WHERE day_utc < ?1", [cf])?,
                deleted_review_outcomes: tx.execute("DELETE FROM review_outcomes WHERE day_utc < ?1", [cf])?,
                deleted_1d: tx.execute("DELETE FROM rollup_1d WHERE day_utc < ?1", [c1d])?,
            })
        })
    }

    pub fn explain_scorecard_plans(&self, query: &ScorecardQuery) -> Result<Vec<String>, AnalyticsError> {
        let (s_ms, e_ms) = day_range_to_utc_ms(query.start_day, query.end_day).ok_or(AnalyticsError::InvalidInput)?;
        Ok(self.with_ro(|conn| {
            let mut plans = Vec::new();
            for (sql, p0, p1) in [
                ("EXPLAIN QUERY PLAN SELECT repo_id,pr_merged FROM rollup_1d WHERE day_utc BETWEEN ?1 AND ?2", i64::from(query.start_day), i64::from(query.end_day)),
                ("EXPLAIN QUERY PLAN SELECT node_id,samples FROM host_balance_1h WHERE hour_ms BETWEEN ?1 AND ?2", s_ms, e_ms),
                ("EXPLAIN QUERY PLAN SELECT id,label FROM dim_dict WHERE kind=?1 AND id>=?2", DimKind::Model as i64, 0),
            ] {
                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query(params![p0, p1])?;
                while let Some(r) = rows.next()? { plans.push(r.get::<_, String>(3)?); }
            }
            Ok(plans)
        })?.unwrap_or_default())
    }
}

fn upsert_rollup_1d(
    tx: &Transaction<'_>, day: i32, d: (i64, i64, i64, i64, i64), v: &[i64; 17],
    flk: Option<&[u8]>, cyc: Option<&[u8]>, rev: Option<&[u8]>,
) -> Result<(), AnalyticsError> {
    let cur: Option<(Vec<u8>, Vec<u8>, Vec<u8>)> = tx.query_row(
        "SELECT ci_flake_hist_blob,cycle_hist_blob,review_hist_blob FROM rollup_1d \
         WHERE day_utc=?1 AND repo_id=?2 AND wave_id=?3 AND provider_id=?4 AND model_id=?5 AND task_class_id=?6",
        params![day, d.0, d.1, d.2, d.3, d.4], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional()?;
    let mf = merge_opt(cur.as_ref().map(|c| c.0.as_slice()), flk, SketchScale::WideLatencyMs);
    let mc = merge_opt(cur.as_ref().map(|c| c.1.as_slice()), cyc, SketchScale::CycleMinutes);
    let mr = merge_opt(cur.as_ref().map(|c| c.2.as_slice()), rev, SketchScale::CycleMinutes);
    tx.execute(
        "INSERT INTO rollup_1d VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26)
         ON CONFLICT(day_utc,repo_id,wave_id,provider_id,model_id,task_class_id) DO UPDATE SET
         pr_merged=pr_merged+excluded.pr_merged, pr_abandoned=pr_abandoned+excluded.pr_abandoned,
         tokens_in=tokens_in+excluded.tokens_in, tokens_cached=tokens_cached+excluded.tokens_cached,
         tokens_write=tokens_write+excluded.tokens_write, tokens_out=tokens_out+excluded.tokens_out,
         tokens_reason=tokens_reason+excluded.tokens_reason, cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd,
         cache_save_micro_usd=cache_save_micro_usd+excluded.cache_save_micro_usd, unpriced_tokens=unpriced_tokens+excluded.unpriced_tokens,
         reviews_total=reviews_total+excluded.reviews_total, reviews_first_accept=reviews_first_accept+excluded.reviews_first_accept,
         reviews_revise=reviews_revise+excluded.reviews_revise, rework_commits_72h=rework_commits_72h+excluded.rework_commits_72h,
         ci_runs_total=ci_runs_total+excluded.ci_runs_total, ci_rerun_pass_same_sha=ci_rerun_pass_same_sha+excluded.ci_rerun_pass_same_sha,
         ci_flake_delay_ms=ci_flake_delay_ms+excluded.ci_flake_delay_ms, ci_flake_hist_blob=?24, cycle_hist_blob=?25, review_hist_blob=?26",
        params![day, d.0, d.1, d.2, d.3, d.4, v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8],
                v[9], v[10], v[11], v[12], v[13], v[14], v[15], v[16], mf, mc, mr],
    )?;
    advance_watermark(tx, "1d", i64::from(day))
}

fn intern_dim(tx: &Transaction<'_>, kind: DimKind, raw: &str) -> Result<i64, AnalyticsError> {
    let (label, k) = (sanitize_dim_label(raw), kind as i64);
    if let Some(id) = tx.query_row("SELECT id FROM dim_dict WHERE kind=?1 AND label=?2", params![k, &label], |r| r.get::<_, i64>(0)).optional()? {
        return Ok(id);
    }
    let next: i64 = tx.query_row("SELECT COALESCE(MAX(id),0)+1 FROM dim_dict WHERE kind=?1", [k], |r| r.get(0))?;
    tx.execute("INSERT INTO dim_dict VALUES (?1,?2,?3)", params![k, next, label])?;
    Ok(next)
}

fn intern_daily_dims(tx: &Transaction<'_>, repo: &str, wave: &str, prov: &str, model: &str, task: &str) -> Result<(i64, i64, i64, i64, i64), AnalyticsError> {
    Ok((intern_dim(tx, DimKind::Repo, repo)?, intern_dim(tx, DimKind::Wave, wave)?,
        intern_dim(tx, DimKind::Provider, prov)?, intern_dim(tx, DimKind::Model, model)?,
        intern_dim(tx, DimKind::TaskClass, task)?))
}

pub(crate) fn load_dim_kind(conn: &Connection, kind: DimKind) -> Result<HashMap<i64, String>, AnalyticsError> {
    let mut stmt = conn.prepare_cached("SELECT id,label FROM dim_dict WHERE kind=?1")?;
    let mut rows = stmt.query([kind as i64])?;
    let mut map = HashMap::new();
    while let Some(r) = rows.next()? {
        if let (Ok(id), Ok(lbl)) = (r.get::<_, i64>(0), r.get::<_, String>(1)) { map.insert(id, lbl); }
    }
    Ok(map)
}

fn advance_watermark(tx: &Transaction<'_>, tier: &str, val: i64) -> Result<(), AnalyticsError> {
    tx.execute(
        "INSERT INTO rollup_watermark VALUES (?1,?2) \
         ON CONFLICT(tier) DO UPDATE SET last_bucket_ms=MAX(last_bucket_ms,excluded.last_bucket_ms)",
        params![tier, val.max(0)],
    )?;
    Ok(())
}

fn merge_or_new(existing: Option<&[u8]>, incoming: &[u8]) -> Vec<u8> {
    existing.and_then(|p| QuantileSketch::merge_blobs(p, incoming).ok()).unwrap_or_else(|| incoming.to_vec())
}
fn merge_opt(existing: Option<&[u8]>, incoming: Option<&[u8]>, scale: SketchScale) -> Vec<u8> {
    match (existing, incoming) {
        (Some(p), Some(n)) => merge_or_new(Some(p), n),
        (Some(p), None) => p.to_vec(),
        (None, Some(n)) => n.to_vec(),
        (None, None) => QuantileSketch::with_scale(scale).to_bytes(),
    }
}
pub(crate) fn merge_blob_into(dst: &mut QuantileSketch, blob: Option<Vec<u8>>) {
    if let Some(b) = blob && let Ok(sk) = QuantileSketch::from_bytes(&b) { let _ = dst.merge(&sk); }
}

/// Bounded SQLite WAL/reclaim maintenance for `analytics.sqlite3`.
pub fn maintain_store(state_dir: &Path) -> crate::db_maintenance::StoreOutcome {
    crate::db_maintenance::maintain_with_opener(state_dir, ANALYTICS_DB_REL, |path, flags| Connection::open_with_flags(path, flags))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn pragmas_strict_without_rowid_and_quick_check_hold() {
        let dir = TempDir::new("fw-analytics-pragmas");
        let store = AnalyticsStore::for_state_dir(dir.path());
        let conn = store.open_rw().unwrap();
        assert_eq!(conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0)).unwrap().to_ascii_lowercase(), "wal");
        assert_eq!(conn.query_row("PRAGMA secure_delete", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("PRAGMA temp_store", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        assert_eq!(conn.query_row("PRAGMA cache_size", [], |r| r.get::<_, i64>(0)).unwrap(), -1024);
        assert_eq!(conn.query_row("PRAGMA soft_heap_limit", [], |r| r.get::<_, i64>(0)).unwrap(), 3_145_728);
        assert_eq!(conn.query_row("PRAGMA mmap_size", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert!(conn.execute("INSERT INTO rollup_watermark VALUES ('5m','bad')", []).is_err());
        drop(conn);
        assert!(store.quick_check().unwrap());
    }

    #[test]
    fn empty_scorecard_returns_null_never_zero_for_all_six_kpis() {
        let dir = TempDir::new("fw-analytics-empty");
        let sc = AnalyticsStore::for_state_dir(dir.path()).query_scorecard(&ScorecardQuery {
            window_label: "30d".into(), start_day: 20261126, end_day: 20261225, repo: None, group_by: GroupBy::None,
        }).unwrap();
        assert!(sc.kpis.first_pass_accept_rate.is_none() && sc.kpis.rework_ratio.is_none());
        assert!(sc.kpis.tokens_per_merged_pr.is_none() && sc.kpis.usd_per_merged_pr.is_none());
        assert!(sc.kpis.cache_net_savings_usd.is_none() && sc.kpis.ci_flake_rate.is_none());
        assert!(sc.kpis.load_balance_jain_index.is_none());
    }

    #[test]
    fn six_anti_vanity_kpis_and_retention_pruning_behave_accurately() {
        let dir = TempDir::new("fw-analytics-kpis");
        let store = AnalyticsStore::for_state_dir(dir.path());
        let day_ms = day_range_to_utc_ms(20261220, 20261220).unwrap().0 + 3_600_000;
        for (id, fam, v, t) in [("r1", "gemini", ReviewVerdict::Accept, 12), ("r2", "codex", ReviewVerdict::Revise, 20), ("rs", "claude", ReviewVerdict::Accept, 5)] {
            store.record_review_outcome(&ReviewOutcomeFact {
                review_id: id.into(), ts_ms: day_ms, repo: "orbis".into(), wave: "w3".into(),
                author_provider: "anthropic".into(), author_model: "claude-opus-5-6".into(),
                author_family: "claude".into(), reviewer_family: fam.into(), task_class: "rust".into(),
                round_num: 1, coverage_complete: true, verdict: v, turnaround_min: t,
            }).unwrap();
        }
        store.record_pr_outcome(&PrOutcomeFact {
            repo: "orbis".into(), pr_number: 101, wave: "w3".into(), author_provider: "anthropic".into(),
            author_model: "claude-opus-5-6".into(), task_class: "rust".into(), outcome: PrOutcomeKind::Merged,
            opened_ms: day_ms - 3_600_000, ready_ms: Some(day_ms - 1_800_000), first_review_ms: Some(day_ms - 900_000),
            closed_ms: day_ms, review_rounds: 1, first_pass_accept: true, rework_commits_72h: 1,
            ci_runs_total: 4, ci_reruns_passed: 1, ci_flake_delay_ms: 90_000, repair_attempts: 1,
            tokens_processed: 100_000, cost_micro_usd: 1_500_000, cost_complete: true,
        }).unwrap();
        store.record_pr_outcome(&PrOutcomeFact {
            repo: "orbis".into(), pr_number: 102, wave: "w3".into(), author_provider: "anthropic".into(),
            author_model: "claude-opus-5-6".into(), task_class: "rust".into(), outcome: PrOutcomeKind::ClosedUnmerged,
            opened_ms: day_ms - 1_200_000, ready_ms: None, first_review_ms: None, closed_ms: day_ms,
            review_rounds: 0, first_pass_accept: false, rework_commits_72h: 0, ci_runs_total: 1,
            ci_reruns_passed: 0, ci_flake_delay_ms: 0, repair_attempts: 0, tokens_processed: 50_000,
            cost_micro_usd: 500_000, cost_complete: true,
        }).unwrap();
        store.record_daily_usage(&DailyUsageFact {
            day_utc: 20261220, repo: "orbis".into(), wave: "w3".into(), provider: "anthropic".into(),
            model: "claude-opus-5-6".into(), task_class: "rust".into(), tokens_in: 10_000,
            tokens_cached: 5_000, tokens_write: 20_000, tokens_out: 2_000, tokens_reason: 0,
            cost_micro_usd: 250_000, cache_save_micro_usd: -1_250_000, unpriced_tokens: 0,
        }).unwrap();
        for node in ["node_1", "node_2"] {
            store.record_host_sample(&HostSampleFact {
                ts_ms: day_ms, node: node.into(), ram_pct: 50.0, cpu_pct: 50.0,
                weight_bp: 100, heavy_jobs_cnt: 1, guard_breached: false, peer_idle: false,
            }).unwrap();
        }
        let sc = store.query_scorecard(&ScorecardQuery {
            window_label: "30d".into(), start_day: 20261201, end_day: 20261225,
            repo: Some("orbis".into()), group_by: GroupBy::Model,
        }).unwrap();
        assert!((sc.kpis.first_pass_accept_rate.unwrap() - 0.5).abs() < 1e-6);
        assert!((sc.kpis.rework_ratio.unwrap() - 2.0).abs() < 1e-6);
        assert!((sc.kpis.usd_per_merged_pr.unwrap() - 2.25).abs() < 1e-6);
        assert!((sc.kpis.cache_net_savings_usd.unwrap() + 1.25).abs() < 1e-6);
        assert!((sc.kpis.ci_flake_rate.unwrap() - 0.2).abs() < 1e-6);
        assert!((sc.kpis.load_balance_jain_index.unwrap() - 1.0).abs() < 1e-6);
        store.record_op_metric(&OpMetricFact {
            ts_ms: day_ms - 10 * DAY_MS, op_kind: OpKind::ModelCall, provider: "anthropic".into(),
            model: "claude-opus-5-6".into(), repo: "orbis".into(), task_class: "rust".into(),
            node: "node_1".into(), duration_ms: 120, failed: false, tokens_in: 100, tokens_cached: 0,
            tokens_write: 0, tokens_out: 50, cost_micro_usd: 1000, cache_save_micro_usd: 0, priced_complete: true,
        }).unwrap();
        let pruned = store.prune_expired(day_ms).unwrap();
        assert_eq!((pruned.deleted_5m, pruned.deleted_1h), (1, 0));
    }

    #[test]
    fn ninety_day_scorecard_p95_under_15ms_zero_full_table_scans_and_under_2mb() {
        let dir = TempDir::new("fw-analytics-90d-perf");
        let store = AnalyticsStore::for_state_dir(dir.path());
        let mut conn = store.open_rw().unwrap();
        let tx = conn.transaction().unwrap();
        let d = intern_daily_dims(&tx, "orbis", "v080", "anthropic", "claude-opus-5-6", "rust").unwrap();
        let (n1, n2) = (intern_dim(&tx, DimKind::Node, "node_1").unwrap(), intern_dim(&tx, DimKind::Node, "node_2").unwrap());
        let (mut flk, mut cyc) = (QuantileSketch::with_scale(SketchScale::WideLatencyMs), QuantileSketch::with_scale(SketchScale::CycleMinutes));
        flk.observe(45_000); cyc.observe(42);
        let (fb, cb) = (flk.to_bytes(), cyc.to_bytes());
        let start_day = 20260927;
        for off in 0..90 {
            let day = shift_day(start_day, off).unwrap();
            for m_off in 0..3 {
                tx.execute(
                    "INSERT INTO rollup_1d VALUES (?1,?2,?3,?4,?5,?6,2,1,50000,40000,5000,10000,1000,\
                     1200000,300000,0,4,3,1,0,10,1,45000,?7,?8,?8)",
                    params![day, d.0, d.1, d.2, d.3 + m_off, d.4, fb, cb],
                ).unwrap();
            }
        }
        let end_day = shift_day(start_day, 89).unwrap();
        let base_h = day_range_to_utc_ms(end_day, end_day).unwrap().0;
        for h in 0..(30 * 24) {
            let hm = base_h - h * BUCKET_1H_MS;
            tx.execute("INSERT INTO host_balance_1h VALUES (?1,?2,720,3600000,2160000,100,2,0,0)", params![hm, n1]).unwrap();
            tx.execute("INSERT INTO host_balance_1h VALUES (?1,?2,720,3240000,1800000,100,2,0,0)", params![hm, n2]).unwrap();
        }
        tx.commit().unwrap();
        drop(conn);
        let query = ScorecardQuery { window_label: "90d".into(), start_day, end_day, repo: None, group_by: GroupBy::Model };
        let plans = store.explain_scorecard_plans(&query).unwrap();
        assert!(!plans.is_empty());
        for p in &plans { assert!(!p.to_ascii_uppercase().contains("SCAN "), "full-table scan: {p}"); }
        let _ = store.query_scorecard(&query).unwrap();
        let mut us = Vec::with_capacity(25);
        for _ in 0..25 {
            let t0 = Instant::now();
            let sc = store.query_scorecard(&query).unwrap();
            us.push(t0.elapsed().as_micros());
            assert_eq!(sc.data_completeness.merged_prs, 540);
        }
        us.sort_unstable();
        let p95_us = us[(95 * us.len()).div_ceil(100) - 1];
        assert!(p95_us < 15_000, "90-day p95 latency {p95_us} us >= 15_000 us");
        assert!(std::fs::metadata(store.db_path()).unwrap().len() < 2 * 1024 * 1024);
        assert!(store.quick_check().unwrap());
    }
}
