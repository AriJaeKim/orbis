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

pub mod backup;
pub use crate::store_migration;

pub use crate::ports::maintenance::*;
use fw_core::coach_sqlite;
#[cfg(test)]
use fw_core::coach_sqlite::{Health, JOURNAL_SIZE_LIMIT_BYTES};
#[cfg(test)]
use rusqlite::Connection;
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
fn dispatch_canonical_store(state_dir: &Path, id: &str) -> Option<StoreOutcome> {
    match id {
        "prompt_turns" => Some(crate::web_host_routes::durable_turn::maintain_store(
            state_dir,
        )),
        "peer_reconciliation" => Some(crate::peer_reconcile::maintain_store(state_dir)),
        "project_memory" => Some(crate::project_memory::maintain_store(state_dir)),
        "idempotency_receipts" => Some(crate::idempotency_receipts::maintain_store(state_dir)),
        "backlog" => Some(crate::backlog::maintain_store(state_dir)),
        "provider_outages" => Some(crate::provider_outage::maintain_store(state_dir)),
        "schedule_state" => Some(crate::schedules::state_db::maintain_store(state_dir)),
        "delivery_obligations" => Some(crate::delivery_ledger::maintain_store(state_dir)),
        "rag_binary_compact" => Some(crate::rag_binary_compact::maintain_store(state_dir)),
        "collab_blackboard" => Some(crate::collab_blackboard::maintain_store(state_dir)),
        "trace_history" => Some(crate::trace_history::maintain_store(state_dir)),
        "completion_outbox_db" | "execution_receipts" | "token_rates"
        | "usage_scan_cache" | "ledger_scan_cache" => {
            let spec = crate::store_registry::active_stores().find(|spec| spec.id == id)?;
            Some(maintain_with_opener(
                state_dir, spec.rel_path, crate::token_economics::state_store::open,
            ))
        }
        "analytics" => {
            let outcome = crate::analytics_sqlite::maintain_store(state_dir);
            if matches!(outcome, StoreOutcome::Maintained(_))
                && crate::analytics_sqlite::AnalyticsStore::for_state_dir(state_dir)
                    .prune_expired(chrono::Utc::now().timestamp_millis())
                    .is_err()
            {
                return Some(StoreOutcome::Failed {
                    hint: "Could not prune expired analytics.",
                });
            }
            Some(outcome)
        }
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
    let mut add = |id, rel_path, outcome| {
        reports.push(StoreReport {
            id,
            rel_path,
            outcome,
        })
    };
    let file = |dir: &Path, rel: &str| maintain_with_opener(dir, rel, coach_sqlite::open);
    add(
        "telemetry",
        "telemetry.sqlite",
        file(state_dir, "telemetry.sqlite"),
    );
    add("symbols", SYMBOLS, file(state_dir, SYMBOLS));
    let Some(fw_dir) = fw_dir.filter(|dir| *dir != state_dir) else {
        return reports;
    };
    add("symbols", SYMBOLS, file(fw_dir, SYMBOLS));
    add(
        "docs",
        "index/docs.sqlite3",
        crate::project_memory::maintain_store(fw_dir),
    );
    for rel in ["lessons/lessons.sqlite3", "lessons.sqlite3"] {
        add("lessons", rel, file(fw_dir, rel));
    }
    for (path, _, _) in crate::rag_collections::shard_files(&fw_dir.join(VECTORS)) {
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        {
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
    background: crate::resource_telemetry::Background,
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
            background: Default::default(),
        }
    }

    pub(crate) fn with_background(mut self, background: crate::resource_telemetry::Background) -> Self {
        self.background = background;
        self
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
        let background = self.background.clone();
        let spawned = thread::Builder::new()
            .name("db-maintenance".into())
            .spawn(move || {
                let _guard = (InFlightGuard(flag), permit);
                RECLAIM_BUDGET.with(|slot| { let _ = slot.set(background); });
                for report in maintain_runtime_stores(&dir, fw_dir.as_deref()) {
                    let hint = match report.outcome {
                        StoreOutcome::Failed { hint } => hint,
                        StoreOutcome::Maintained(Checkpoint::Busy) => {
                            "a reader or writer kept the WAL in use"
                        }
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod registry_tests;
