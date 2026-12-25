//! Persisted tool-call and subagent history (`trace-history.sqlite3`).
//!
//! The in-memory prompt trace stays the live buffer. This keeps a redacted,
//! bounded copy that survives a restart. The file is created by the first
//! recorded trace, and `ORBIS_TRACE_HISTORY=0` stops recording.
#![forbid(unsafe_code)]

mod retention;
mod store;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use fw_contract::trace_history::{TraceDetailPage, TraceRetentionPolicy, TraceSummaryRow};
use rusqlite::Connection;

pub(crate) use store::maintain_store;

pub(crate) const UNKNOWN: &str = "unknown";

/// One observation of a tool call or subagent. Text is redacted by the store.
#[derive(Debug, Clone, Copy)]
pub struct TraceRecord<'a> {
    pub thread_id: Option<&'a str>,
    pub run_id: &'a str,
    pub call_id: &'a str,
    pub tool_name: Option<&'a str>,
    pub state: &'a str,
    pub output: Option<&'a str>,
    pub finished: bool,
    pub timing: Timing,
}

/// Where a duration comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    /// Offset from the start of the turn, when the producer measured one.
    Turn(Option<u64>),
    /// The observations arrive as things happen, so the clock measures them.
    Wall,
}

pub struct TraceHistory {
    path: PathBuf,
    policy: Mutex<TraceRetentionPolicy>,
    db: Mutex<Option<Connection>>,
    warned: AtomicBool,
}

impl std::fmt::Debug for TraceHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TraceHistory")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl TraceHistory {
    #[must_use]
    pub fn new(state_dir: &Path, policy: TraceRetentionPolicy) -> Self {
        let history = Self {
            path: state_dir.join(store::FILE_NAME),
            policy: Mutex::new(policy),
            db: Mutex::new(None),
            warned: AtomicBool::new(false),
        };
        // A policy saved earlier outlives the process.
        if let Ok(Some(Some(saved))) = history.with_db(false, |db| store::load_policy(db)) {
            history.set_policy(saved);
        }
        history
    }

    /// The one handle this process uses for `state_dir`.
    pub fn shared(state_dir: &Path) -> Arc<Self> {
        static OPEN: OnceLock<Mutex<BTreeMap<PathBuf, Weak<TraceHistory>>>> = OnceLock::new();
        let mut open = lock(OPEN.get_or_init(Mutex::default));
        if let Some(history) = open.get(state_dir).and_then(Weak::upgrade) {
            return history;
        }
        let history = Arc::new(Self::new(state_dir, TraceRetentionPolicy::default()));
        open.insert(state_dir.to_path_buf(), Arc::downgrade(&history));
        history
    }

    /// The policy in force. `ORBIS_TRACE_HISTORY=0` overrides a saved one.
    pub fn policy(&self) -> TraceRetentionPolicy {
        let mut policy = *lock(&self.policy);
        policy.enabled &= std::env::var_os("ORBIS_TRACE_HISTORY").is_none_or(|v| v != "0");
        policy
    }

    pub fn set_policy(&self, policy: TraceRetentionPolicy) {
        *lock(&self.policy) = policy;
    }

    /// Save new bounds and apply them now. Returns the number of rows removed.
    pub fn update_policy(&self, policy: TraceRetentionPolicy) -> rusqlite::Result<usize> {
        let removed = self.with_db(true, |db| {
            store::save_policy(db, &policy)?;
            retention::enforce(db, &policy, now_ms())
        })?;
        self.set_policy(policy);
        Ok(removed.unwrap_or_default())
    }

    /// Record one observation. History is best effort: a failure is reported
    /// once and never interrupts the turn that produced it.
    pub fn record(&self, record: &TraceRecord<'_>) {
        let policy = self.policy();
        if !policy.enabled {
            return;
        }
        let written = self.with_db(true, |db| {
            store::record(db, &policy, record, now_ms())?;
            retention::enforce(db, &policy, now_ms())
        });
        if written.is_err() && !self.warned.swap(true, Ordering::Relaxed) {
            eprintln!("fw-daemon: trace history write failed");
        }
    }

    /// Newest first. Pass the last row's `id` as `before_id` for the next page.
    pub fn list(
        &self,
        thread_id: Option<&str>,
        before_id: Option<i64>,
        limit: usize,
    ) -> rusqlite::Result<Vec<TraceSummaryRow>> {
        self.with_db(false, |db| store::list(db, thread_id, before_id, limit))
            .map(Option::unwrap_or_default)
    }

    pub fn detail(
        &self,
        id: i64,
        offset: u64,
        limit: u64,
    ) -> rusqlite::Result<Option<TraceDetailPage>> {
        self.with_db(false, |db| store::detail(db, id, offset, limit))
            .map(Option::flatten)
    }

    /// Apply the age and size bounds now. Returns the number of rows removed.
    pub fn enforce_retention(&self) -> rusqlite::Result<usize> {
        let policy = self.policy();
        self.with_db(false, |db| retention::enforce(db, &policy, now_ms()))
            .map(Option::unwrap_or_default)
    }

    pub fn delete_all(&self) -> rusqlite::Result<usize> {
        self.with_db(false, |db| retention::delete(db, None))
            .map(Option::unwrap_or_default)
    }

    pub fn delete_thread(&self, thread_id: &str) -> rusqlite::Result<usize> {
        self.with_db(false, |db| retention::delete(db, Some(thread_id)))
            .map(Option::unwrap_or_default)
    }

    /// `None` when nothing was ever recorded and `create` is off.
    fn with_db<T>(
        &self,
        create: bool,
        run: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Option<T>> {
        let mut slot = lock(&self.db);
        // A removed state directory must not leave writes going to an unlinked file.
        if !store::exists(&self.path)? {
            *slot = None;
            if !create {
                return Ok(None);
            }
        }
        let db = match slot.as_mut() {
            Some(db) => db,
            None => slot.insert(store::open(&self.path)?),
        };
        run(db).map(Some)
    }
}
