//! Stuck-turn watchdog for T3 threads with a queued `freshContext=true` restore.
//!
//! When an open active turn stalls while an `auto_clear` / `auto_restore` fresh-context run is
//! queued behind it, the queued restore can starve indefinitely. This watchdog runs bounded
//! background passes over T3's read-only projection database and escalates ONLY when:
//! 1. A queued `freshContext=true` restore run is waiting on the thread.
//! 2. The active turn (`running`/`starting`/`preparing`, never `waiting` on a user question)
//!    exceeds [`WatchdogConfig::stuck_turn_age_secs`] AND has had no tool/item/assistant activity
//!    within [`WatchdogConfig::stuck_turn_idle_secs`].
//! 3. Neither this checkpoint/restore attempt nor active turn has already been escalated for the
//!    chosen action in the durable file-locked ledger.
//!
//! Escalation behavior:
//! - Fresh verified bookmark within [`WatchdogConfig::bookmark_freshness_secs`]: send
//!   `t3_thread_send` with `mode="restart"` and `freshContext=true`.
//! - Stale or missing bookmark: send `t3_thread_send` with `mode="steer"` asking the thread to
//!   checkpoint and end its turn first (once per checkpoint/turn; never blindly restarts).

mod ledger;
mod scan;

use self::{
    ledger::{SettleOutcome, reserve_attempt, settle_attempt},
    scan::collect_candidates_counted,
};
use super::{
    DeliveryError, DeliveryMode, LiveServices, MAX_BODY, bridge, cache, local_runtime, mcp, open,
    sendable, thread_binding,
};
use crate::threads::{
    ThreadKey, ThreadStore,
    bookmark::{BookmarkSource, VerifiedBookmark},
    profile::ThreadProfile,
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Minimum active-turn age before the watchdog considers a turn stuck (seconds).
pub(crate) const DEFAULT_STUCK_TURN_AGE_SECS: i64 = 15 * 60;
/// Minimum time since the last tool/item/message update before a turn is considered idle (seconds).
pub(crate) const DEFAULT_STUCK_TURN_IDLE_SECS: i64 = 5 * 60;
/// Maximum age of a verified bookmark that qualifies for automatic `restart` + `freshContext=true` (seconds).
pub(crate) const DEFAULT_BOOKMARK_FRESHNESS_SECS: i64 = 30 * 60;
/// Default interval between background watchdog sweeps (seconds).
pub(crate) const DEFAULT_WATCHDOG_TICK_INTERVAL_SECS: u64 = 60;

const MIN_STUCK_TURN_AGE_SECS: i64 = 60;
const MIN_STUCK_TURN_IDLE_SECS: i64 = 30;
const MIN_BOOKMARK_FRESHNESS_SECS: i64 = 60;
const MAX_THRESHOLD_SECS: i64 = 86_400;
const MAX_CLOCK_SKEW_SECS: i64 = 60;
const MS_PER_SEC: i64 = 1_000;
const REQUEST_ID_HASH_HEX_LEN: usize = 24;

const ENV_STUCK_TURN_AGE_SECS: &str = "FW_STUCK_TURN_AGE_SECS";
const ENV_STUCK_TURN_IDLE_SECS: &str = "FW_STUCK_TURN_IDLE_SECS";
const ENV_BOOKMARK_FRESHNESS_SECS: &str = "FW_STUCK_TURN_BOOKMARK_FRESHNESS_SECS";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WatchdogConfig {
    pub(crate) stuck_turn_age_secs: i64,
    pub(crate) stuck_turn_idle_secs: i64,
    pub(crate) bookmark_freshness_secs: i64,
    pub(crate) tick_interval: Duration,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            stuck_turn_age_secs: DEFAULT_STUCK_TURN_AGE_SECS,
            stuck_turn_idle_secs: DEFAULT_STUCK_TURN_IDLE_SECS,
            bookmark_freshness_secs: DEFAULT_BOOKMARK_FRESHNESS_SECS,
            tick_interval: Duration::from_secs(DEFAULT_WATCHDOG_TICK_INTERVAL_SECS),
        }
    }
}

impl WatchdogConfig {
    pub(crate) fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Some(secs) = parse_env_i64(ENV_STUCK_TURN_AGE_SECS, MIN_STUCK_TURN_AGE_SECS, MAX_THRESHOLD_SECS) {
            cfg.stuck_turn_age_secs = secs;
        }
        if let Some(secs) = parse_env_i64(ENV_STUCK_TURN_IDLE_SECS, MIN_STUCK_TURN_IDLE_SECS, MAX_THRESHOLD_SECS) {
            cfg.stuck_turn_idle_secs = secs;
        }
        if let Some(secs) = parse_env_i64(ENV_BOOKMARK_FRESHNESS_SECS, MIN_BOOKMARK_FRESHNESS_SECS, MAX_THRESHOLD_SECS) {
            cfg.bookmark_freshness_secs = secs;
        }
        cfg
    }
}

fn parse_env_i64(key: &str, min: i64, max: i64) -> Option<i64> {
    std::env::var(key)
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .map(|val| val.clamp(min, max))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EscalationAction {
    RestartFresh,
    Steer,
}

impl EscalationAction {
    fn as_watchdog_mode(self) -> mcp::WatchdogMode {
        match self {
            Self::RestartFresh => mcp::WatchdogMode::RestartFresh,
            Self::Steer => mcp::WatchdogMode::Steer,
        }
    }

    fn request_prefix(self) -> &'static str {
        match self {
            Self::RestartFresh => "fw-watchdog-restart-",
            Self::Steer => "fw-watchdog-steer-",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BookmarkStatus {
    Fresh {
        sha256: String,
        prompt_context: String,
        ml_tainted: bool,
    },
    Stale {
        age_secs: i64,
    },
    Missing,
}

impl BookmarkStatus {
    fn label(&self) -> &'static str {
        match self {
            Self::Fresh { .. } => "fresh",
            Self::Stale { .. } => "stale",
            Self::Missing => "missing",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CandidateTurn {
    pub(crate) thread_id: String,
    pub(crate) active_run_id: String,
    pub(crate) active_started_at_ms: i64,
    pub(crate) last_activity_ms: i64,
    pub(crate) queued_run_id: String,
    pub(crate) queued_checkpoint_id: Option<String>,
    pub(crate) ddca: Option<crate::immune_ddca::DdcaContext>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EscalationPlan {
    pub(crate) thread_id: String,
    pub(crate) action: EscalationAction,
    pub(crate) checkpoint_id: String,
    pub(crate) active_run_id: String,
    pub(crate) queued_run_id: String,
    pub(crate) bookmark_sha256: Option<String>,
    pub(crate) request_id: String,
    pub(crate) message: String,
    pub(crate) turn_age_secs: i64,
    pub(crate) idle_secs: i64,
    pub(crate) bookmark_label: &'static str,
    pub(crate) ml_tainted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkipReason {
    TurnTooYoung,
    RecentActivity,
    MlIsolationBlocked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EscalationDecision {
    Skip(SkipReason),
    Escalate(Box<EscalationPlan>),
}

/// Summary of one watchdog pass for diagnostics and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PassReport {
    pub(crate) scanned: usize,
    pub(crate) restarted: usize,
    pub(crate) steered: usize,
    pub(crate) deduplicated: usize,
    pub(crate) skipped: usize,
    pub(crate) failed: usize,
    pub(crate) ddca_warned: usize,
    pub(crate) ddca_quarantined: usize,
}

/// Non-overlapping background ticker for the stuck-turn watchdog.
pub(crate) struct StuckTurnWatchdog {
    config: WatchdogConfig,
    cursor: Arc<Mutex<scan::Cursor>>,
    empty_cache: Arc<Mutex<Option<scan::DbWalStamp>>>,
    running: Arc<AtomicBool>,
    next_due: Arc<Mutex<Option<Instant>>>,
}

/// Resets `running` and schedules `next_due` on normal return OR unwind panic.
struct RunGuard {
    running: Arc<AtomicBool>,
    next_due: Arc<Mutex<Option<Instant>>>,
    tick_interval: Duration,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut guard = self.next_due.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(Instant::now() + self.tick_interval);
        self.running.store(false, Ordering::Release);
    }
}

impl StuckTurnWatchdog {
    pub(crate) fn from_env() -> Self {
        Self::with_config(WatchdogConfig::from_env())
    }

    pub(crate) fn with_config(config: WatchdogConfig) -> Self {
        Self {
            config,
            cursor: Arc::default(),
            empty_cache: Arc::default(),
            running: Arc::new(AtomicBool::new(false)),
            next_due: Arc::new(Mutex::new(None)),
        }
    }

    /// Start one background watchdog sweep when the tick interval has elapsed and no previous
    /// sweep is still running.
    pub(crate) fn spawn_tick_if_due(
        &self,
        live: &LiveServices,
        threads: Arc<Mutex<ThreadStore>>,
        permit: impl Send + 'static,
    ) -> bool {
        let (Some(_), Some(userdata)) = (live.daemon_dir.as_deref(), live.bridge_userdata.as_deref()) else {
            return false;
        };
        let now = Instant::now();
        if self.next_due.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|due| now < due) {
            return false;
        }
        if matches!(crate::storage::regular_exists_no_follow(&userdata.join("server-runtime.json")), Ok(false)) {
            cache::forget(userdata);
            *self.empty_cache.lock().unwrap_or_else(PoisonError::into_inner) = None;
            *self.next_due.lock().unwrap_or_else(PoisonError::into_inner) = Some(now + self.config.tick_interval);
            return false;
        }
        // Only skip when a completed full-cursor pass proved zero queued fresh-context rows AND
        // main DB + `-wal` + `-shm` header are all unchanged. Any non-empty queue or WAL write rescans.
        let cached = self.empty_cache.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(stamp) = cached && scan::db_wal_stamp(userdata).as_ref() == Some(&stamp) {
            *self.next_due.lock().unwrap_or_else(PoisonError::into_inner) = Some(now + self.config.tick_interval);
            return false;
        }
        let live = live.clone();
        let config = self.config;
        let cursor = Arc::clone(&self.cursor);
        let empty_cache = Arc::clone(&self.empty_cache);
        self.spawn_worker_if_due(permit, move || {
            let _ = run_page_with_cache(
                &live, &threads, config, || chrono::Utc::now().timestamp_millis(), &cursor,
                Some(&empty_cache),
                |userdata, port, plan, recheck| {
                    mcp::send_watchdog(
                        userdata, port, &plan.thread_id, &plan.message,
                        plan.action.as_watchdog_mode(), &plan.request_id, Some(recheck),
                    )
                },
            );
        })
    }

    pub(super) fn spawn_worker_if_due(
        &self,
        permit: impl Send + 'static,
        work: impl FnOnce() + Send + 'static,
    ) -> bool {
        let now = Instant::now();
        let guard = self.next_due.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_some_and(|due| now < due) {
            return false;
        }
        drop(guard);
        if self
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        let tick_interval = self.config.tick_interval;
        let running = Arc::clone(&self.running);
        let next_due = Arc::clone(&self.next_due);
        let spawned = thread::Builder::new()
            .name("fw-stuck-turn-watchdog".into())
            .spawn(move || {
                let _permit = permit;
                let _guard = RunGuard {
                    running,
                    next_due,
                    tick_interval,
                };
                work();
            });
        if spawned.is_err() {
            self.running.store(false, Ordering::Release);
            return false;
        }
        true
    }
}

/// Evaluate whether a candidate stuck turn should escalate to `restart` + `freshContext=true`,
/// send a `steer` asking for a checkpoint, or be skipped.
pub(crate) fn decide_escalation(
    candidate: &CandidateTurn,
    bookmark: &BookmarkStatus,
    config: WatchdogConfig,
    now_ms: i64,
    ml_target_allowed: bool,
) -> EscalationDecision {
    let turn_age_secs = elapsed_secs(now_ms, candidate.active_started_at_ms);
    if turn_age_secs < config.stuck_turn_age_secs {
        return EscalationDecision::Skip(SkipReason::TurnTooYoung);
    }
    let last_activity_ms = candidate
        .active_started_at_ms
        .max(candidate.last_activity_ms);
    let idle_secs = elapsed_secs(now_ms, last_activity_ms);
    if idle_secs < config.stuck_turn_idle_secs {
        return EscalationDecision::Skip(SkipReason::RecentActivity);
    }
    if !ml_target_allowed {
        return EscalationDecision::Skip(SkipReason::MlIsolationBlocked);
    }
    let ddca_tag = candidate.ddca.filter(|d| d.verdict.is_anomalous()).map(|d| {
        format!(" [ddca={} reason={} k={}m]", d.verdict.as_str(), d.reason.as_str(), d.k_milli)
    }).unwrap_or_default();
    match bookmark {
        BookmarkStatus::Fresh {
            sha256,
            prompt_context,
            ml_tainted,
        } => {
            let checkpoint_id = candidate
                .queued_checkpoint_id
                .clone()
                .unwrap_or_else(|| format!("bookmark:{sha256}"));
            let request_id = deterministic_request_id(
                EscalationAction::RestartFresh,
                &candidate.thread_id,
                &checkpoint_id,
            );
            let header = format!(
                "[stuck-turn-watchdog] Escalated stuck turn (`{}`) after {}s active / {}s idle \
                 to fresh-context restart for checkpoint `{}`.{ddca_tag}\n\n",
                candidate.active_run_id, turn_age_secs, idle_secs, checkpoint_id
            );
            let body_budget = MAX_BODY.saturating_sub(header.len());
            let clean_context = crate::harness_api::redact_text(prompt_context);
            let clipped = crate::dynamic_rag::truncate_utf8_bytes(&clean_context, body_budget);
            let message = format!("{header}{clipped}");
            EscalationDecision::Escalate(Box::new(EscalationPlan {
                thread_id: candidate.thread_id.clone(),
                action: EscalationAction::RestartFresh,
                checkpoint_id,
                active_run_id: candidate.active_run_id.clone(),
                queued_run_id: candidate.queued_run_id.clone(),
                bookmark_sha256: Some(sha256.clone()),
                request_id,
                message,
                turn_age_secs,
                idle_secs,
                bookmark_label: bookmark.label(),
                ml_tainted: *ml_tainted,
            }))
        }
        BookmarkStatus::Stale { .. } | BookmarkStatus::Missing => {
            let checkpoint_id = candidate
                .queued_checkpoint_id
                .clone()
                .unwrap_or_else(|| format!("turn:{}", candidate.active_run_id));
            let request_id = deterministic_request_id(
                EscalationAction::Steer,
                &candidate.thread_id,
                &checkpoint_id,
            );
            let message = format!(
                "[stuck-turn-watchdog] A fresh-context restore is queued for this thread, \
                 but no fresh bookmark was found (turn `{}` active {}s, idle {}s). \
                 Please checkpoint and end your turn now so the queued restore can proceed.{ddca_tag}",
                candidate.active_run_id, turn_age_secs, idle_secs
            );
            EscalationDecision::Escalate(Box::new(EscalationPlan {
                thread_id: candidate.thread_id.clone(),
                action: EscalationAction::Steer,
                checkpoint_id,
                active_run_id: candidate.active_run_id.clone(),
                queued_run_id: candidate.queued_run_id.clone(),
                bookmark_sha256: None,
                request_id,
                message,
                turn_age_secs,
                idle_secs,
                bookmark_label: bookmark.label(),
                ml_tainted: false,
            }))
        }
    }
}

#[cfg(test)]
fn run_pass_with<F>(
    live: &LiveServices,
    threads: &Mutex<ThreadStore>,
    config: WatchdogConfig,
    now_ms: i64,
    send: F,
) -> PassReport
where
    F: FnMut(&Path, u16, &EscalationPlan, &dyn Fn(bool) -> bool) -> Result<Value, DeliveryError>,
{
    run_page_with(live, threads, config, || now_ms, &Mutex::default(), send)
}

#[cfg(test)]
fn run_page_with<F>(
    live: &LiveServices,
    threads: &Mutex<ThreadStore>,
    config: WatchdogConfig,
    clock: impl Fn() -> i64,
    cursor: &Mutex<scan::Cursor>,
    send: F,
) -> PassReport
where
    F: FnMut(&Path, u16, &EscalationPlan, &dyn Fn(bool) -> bool) -> Result<Value, DeliveryError>,
{
    run_page_with_cache(live, threads, config, clock, cursor, None, send)
}

fn run_page_with_cache<F>(
    live: &LiveServices,
    threads: &Mutex<ThreadStore>,
    config: WatchdogConfig,
    clock: impl Fn() -> i64,
    cursor: &Mutex<scan::Cursor>,
    empty_cache: Option<&Mutex<Option<scan::DbWalStamp>>>,
    mut send: F,
) -> PassReport
where
    F: FnMut(&Path, u16, &EscalationPlan, &dyn Fn(bool) -> bool) -> Result<Value, DeliveryError>,
{
    let now_ms = clock();
    let mut report = PassReport::default();
    let (Some(daemon_dir), Some(userdata)) = (
        live.daemon_dir.as_deref(),
        live.bridge_userdata.as_deref(),
    ) else {
        return report;
    };
    if crate::estop::active(daemon_dir) {
        return report;
    }
    let Some(service) = bridge(Some(live)).filter(|s| s.up) else {
        cache::forget(userdata);
        return report;
    };
    if !local_runtime(userdata, service.port) {
        return report;
    }
    let stamp_before = empty_cache.and_then(|_| scan::db_wal_stamp(userdata));
    let (candidates, raw_queued, completed_full_pass) = {
        let Ok(db) = open(userdata) else {
            return report;
        };
        let mut cursor = cursor.lock().unwrap_or_else(PoisonError::into_inner);
        let started_at_beginning = cursor.is_none();
        let (candidates, raw_queued) = collect_candidates_counted(&db, daemon_dir, &mut cursor);
        (candidates, raw_queued, started_at_beginning && cursor.is_none())
    };
    if let Some(slot) = empty_cache {
        let next_cache = if completed_full_pass && raw_queued == 0 {
            stamp_before.filter(|before| scan::db_wal_stamp(userdata).as_ref() == Some(before))
        } else {
            None
        };
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = next_cache;
    }
    report.scanned = candidates.len();
    let ml_isolation = crate::toggles::ml_isolation_enabled(daemon_dir);
    for candidate in candidates {
        if crate::estop::active(daemon_dir) {
            break;
        }
        if let Some(d) = candidate.ddca {
            match d.verdict {
                crate::immune_ddca::DdcaVerdict::Warn => report.ddca_warned += 1,
                crate::immune_ddca::DdcaVerdict::Quarantine => report.ddca_quarantined += 1,
                crate::immune_ddca::DdcaVerdict::Normal => {}
            }
        }
        let bookmark = load_bookmark_status(
            threads,
            &candidate.thread_id,
            candidate.active_started_at_ms,
            &clock,
            config,
        );
        let profile_ml_excluded = crate::wake_inbox::delivery_adapter::profile_excluded(
            threads,
            &format!("t3:{}", candidate.thread_id),
        );
        let ml_target_allowed = if (matches!(bookmark, BookmarkStatus::Fresh { ml_tainted: true, .. })
            || profile_ml_excluded)
            && ml_isolation
        {
            thread_binding(userdata, &candidate.thread_id, DeliveryMode::Auto).is_some()
        } else {
            true
        };
        let plan = match decide_escalation(
            &candidate,
            &bookmark,
            config,
            now_ms,
            ml_target_allowed,
        ) {
            EscalationDecision::Skip(reason) => {
                if reason == SkipReason::MlIsolationBlocked {
                    eprintln!(
                        "[stuck-turn-watchdog] skipped thread={} active_run={} reason=ml_isolation_blocked",
                        candidate.thread_id, candidate.active_run_id
                    );
                }
                report.skipped += 1;
                continue;
            }
            EscalationDecision::Escalate(plan) => plan,
        };
        match reserve_attempt(daemon_dir, &plan, now_ms) {
            Ok(true) => {}
            Ok(false) => {
                report.deduplicated += 1;
                continue;
            }
            Err(err) => {
                eprintln!(
                    "[stuck-turn-watchdog] ledger unavailable for thread={}: {err}",
                    plan.thread_id
                );
                report.failed += 1;
                continue;
            }
        }
        let thread_id = plan.thread_id.clone();
        let active_run_id = plan.active_run_id.clone();
        let queued_run_id = plan.queued_run_id.clone();
        let ml_tainted_restart =
            plan.action == EscalationAction::RestartFresh && plan.ml_tainted;
        let still_stuck = || {
            if crate::estop::active(daemon_dir)
                || !local_runtime(userdata, service.port)
                || !sendable(daemon_dir, &thread_id)
            {
                return false;
            }
            let Ok(db) = open(userdata) else {
                return false;
            };
            scan::verify_candidate_still_stuck(
                &db,
                &thread_id,
                &active_run_id,
                &queued_run_id,
                config,
                clock(),
            )
        };
        let recheck = |persist: bool| {
            // Check first so a settled turn never triggers takeover side effects.
            if !still_stuck() {
                return false;
            }
            let restricted = ml_tainted_restart
                || crate::wake_inbox::delivery_adapter::profile_excluded(
                    threads,
                    &format!("t3:{thread_id}"),
                );
            if restricted
                && crate::toggles::ml_isolation_enabled(daemon_dir)
                && thread_binding(userdata, &thread_id, DeliveryMode::Auto).is_none()
            {
                return false;
            }
            if ml_tainted_restart
                && persist
                && !threads
                    .lock()
                    .is_ok_and(|s| s.reconcile_takeover(&thread_id, None, true).is_ok())
            {
                return false;
            }
            // Profile checks and takeover reconciliation can wait on session
            // and file locks. Re-read the exact bookmark after those waits.
            if let Some(expected) = &plan.bookmark_sha256 {
                let current = load_bookmark_status(
                    threads, &thread_id, candidate.active_started_at_ms, &clock, config,
                );
                if !matches!(
                    current,
                    BookmarkStatus::Fresh { ref sha256, ml_tainted, .. }
                        if sha256 == expected && (!ml_tainted || restricted)
                ) {
                    return false;
                }
            }
            // The bookmark read waits on the same locks. Confirm last that the
            // queued run is still pending and the active run has not finished.
            still_stuck()
        };
        match send(userdata, service.port, &plan, &recheck) {
            Ok(_) => {
                let _ = settle_attempt(daemon_dir, &plan.request_id, SettleOutcome::Sent);
                cache::forget(userdata);
                log_escalation(&plan, "sent");
                match plan.action {
                    EscalationAction::RestartFresh => report.restarted += 1,
                    EscalationAction::Steer => report.steered += 1,
                }
            }
            Err(DeliveryError::Unconfirmed) => {
                let _ = settle_attempt(daemon_dir, &plan.request_id, SettleOutcome::Uncertain);
                cache::forget(userdata);
                log_escalation(&plan, "unconfirmed");
                report.failed += 1;
            }
            Err(_) => {
                let _ = settle_attempt(daemon_dir, &plan.request_id, SettleOutcome::Release);
                report.failed += 1;
            }
        }
    }
    report
}

fn log_escalation(plan: &EscalationPlan, outcome: &str) {
    let action = match plan.action {
        EscalationAction::RestartFresh => "restart(freshContext=true)",
        EscalationAction::Steer => "steer",
    };
    eprintln!(
        "[stuck-turn-watchdog] outcome={outcome} thread={} action={action} \
         active_run={} queued_run={} checkpoint={} turn_age_s={} idle_s={} bookmark={}",
        plan.thread_id,
        plan.active_run_id,
        plan.queued_run_id,
        plan.checkpoint_id,
        plan.turn_age_secs,
        plan.idle_secs,
        plan.bookmark_label
    );
}

fn load_bookmark_status(
    threads: &Mutex<ThreadStore>,
    thread_id: &str,
    active_started_at_ms: i64,
    clock: &impl Fn() -> i64,
    config: WatchdogConfig,
) -> BookmarkStatus {
    let Ok(key) = ThreadKey::parse(&format!("t3:{thread_id}")) else {
        return BookmarkStatus::Missing;
    };
    let Ok(store) = threads.lock() else {
        return BookmarkStatus::Missing;
    };
    let Ok((profile, Some(verified))) = store.load_bookmark_with_profile(&key) else {
        return BookmarkStatus::Missing;
    };
    // Waiting on either the session mutex or the file lock can exhaust the
    // freshness budget. Sample only after the verified read is complete.
    classify_bookmark(&verified, &profile, active_started_at_ms, clock(), config)
}

pub(super) fn classify_bookmark(
    verified: &VerifiedBookmark,
    profile: &ThreadProfile,
    active_started_at_ms: i64,
    now_ms: i64,
    config: WatchdogConfig,
) -> BookmarkStatus {
    if verified.is_context_reset()
        || profile.may_have_reset(Some(&verified.bookmark.content_sha256))
    {
        return BookmarkStatus::Missing;
    }
    let Ok(saved) = DateTime::parse_from_rfc3339(&verified.bookmark.saved_at) else {
        return BookmarkStatus::Missing;
    };
    let saved_ms = saved.timestamp_millis();
    let max_skew_ms = MAX_CLOCK_SKEW_SECS.saturating_mul(MS_PER_SEC);
    if saved_ms > now_ms.saturating_add(max_skew_ms) {
        return BookmarkStatus::Missing;
    }
    let age_secs = elapsed_secs(now_ms, saved_ms);
    let runtime = &profile.runtime;
    let sha = verified.bookmark.content_sha256.as_str();
    if age_secs > config.bookmark_freshness_secs
        || runtime.last_restore_sha.as_deref() == Some(sha)
        || runtime.restored_bookmark_sha.as_deref() == Some(sha)
        || runtime.last_bookmark_sha.as_deref().is_some_and(|latest| latest != sha)
        || runtime.generation > verified.bookmark.generation
        || verified.bookmark.source == BookmarkSource::AutoCompact
        || saved_ms < active_started_at_ms
    {
        return BookmarkStatus::Stale { age_secs };
    }
    let prompt_context = verified.prompt_context();
    let ml_tainted = profile.bindings.ml_claude_excluded == Some(true)
        || crate::dispatch_eval::ml_isolation::marker(&prompt_context)
        || crate::dispatch_eval::ml_isolation::marker(&verified.bookmark.summary);
    BookmarkStatus::Fresh {
        sha256: verified.bookmark.content_sha256.clone(),
        prompt_context,
        ml_tainted,
    }
}

pub(super) fn elapsed_secs(now_ms: i64, then_ms: i64) -> i64 {
    if now_ms <= then_ms {
        0
    } else {
        now_ms.saturating_sub(then_ms) / MS_PER_SEC
    }
}

fn deterministic_request_id(
    action: EscalationAction,
    thread_id: &str,
    checkpoint_id: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(action.request_prefix().as_bytes());
    hasher.update([0]);
    hasher.update(thread_id.as_bytes());
    hasher.update([0]);
    hasher.update(checkpoint_id.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!(
        "{}{}",
        action.request_prefix(),
        &digest[..REQUEST_ID_HASH_HEX_LEN]
    )
}

#[cfg(test)]
#[path = "stuck_turn_watchdog_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "stuck_turn_watchdog_regression_tests.rs"]
mod regression_tests;
