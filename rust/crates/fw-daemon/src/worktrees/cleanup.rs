//! Conservative garbage collection. Never force removal or recursively erase orphans.
use super::{git::*, lifecycle::*, validation::*, *};
use crate::{runner::SessionService, slot_refill_publisher as slots, storage};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Instant,
};

pub(in crate::worktrees) const QUARANTINE_PREFIX: &str = ".orbis-gc-deleting-";

pub(in crate::worktrees) fn quarantine_name() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("randomness unavailable"))?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    Ok(format!(
        "{QUARANTINE_PREFIX}{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Process-wide set of quarantine directories currently being deleted by a live owner.
fn in_flight() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static SET: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    SET.get_or_init(Default::default)
}

/// RAII registration of one quarantine path. Whoever holds it owns the deletion; a concurrent
/// manual removal or cleanup pass must skip the path instead of racing its file handles.
#[derive(Debug)]
pub(in crate::worktrees) struct QuarantineGuard(PathBuf);
impl QuarantineGuard {
    /// `None` when another owner already registered this path.
    pub(in crate::worktrees) fn acquire(path: &Path) -> Option<Self> {
        let key = match (path.parent().map(fs::canonicalize), path.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => path.to_path_buf(),
        };
        Self::acquire_canonical(&key)
    }

    pub(in crate::worktrees) fn acquire_canonical(key: &Path) -> Option<Self> {
        let mut set = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        set.insert(key.to_path_buf())
            .then(|| Self(key.to_path_buf()))
    }
}
impl Drop for QuarantineGuard {
    fn drop(&mut self) {
        in_flight()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

pub(in crate::worktrees) use super::service::enqueue_graveyard_ticket;
#[cfg(test)]
pub(in crate::worktrees) use super::service::{
    GRAVEYARD_WORKERS, graveyard_worker_count, wait_for_graveyard_idle,
};

const DEFAULT_MIN_IDLE_SECS: u64 = 1800;
const DEFAULT_INTERVAL_SECS: u64 = 900;
const BATCH: usize = 64;
const SUMMARY: &str = "worktree_prune.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub dry_run: bool,
    #[serde(default, deserialize_with = "parse_idle")]
    pub min_idle_secs: Option<u64>,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub(crate) struct Summary {
    last_run_ms: i64,
    removed_count: usize,
    skipped_active: usize,
    skipped_dirty: usize,
    skipped_unpushed: usize,
    skipped_unknown: usize,
    dry_run: bool,
    candidates: Vec<String>,
}
#[derive(Debug)]
struct Runtime {
    dir: PathBuf,
    sessions: Weak<SessionService>,
    shared: bool,
}
#[derive(Debug)]
pub(super) struct Cleanup {
    enabled: bool,
    interval: Duration,
    ttl: u64,
    runtime: OnceLock<Runtime>,
    last: Mutex<Option<Summary>>,
    cursor: Mutex<String>,
}
impl Default for Cleanup {
    fn default() -> Self {
        Self::new(&WorktreeConfig::default())
    }
}
impl Cleanup {
    pub(super) fn shared(&self) -> bool {
        self.runtime.get().is_some_and(|rt| rt.shared)
    }
    pub(super) fn new(c: &WorktreeConfig) -> Self {
        Self {
            enabled: c.auto_prune.unwrap_or(true),
            interval: Duration::from_secs(
                c.prune_interval_secs
                    .unwrap_or(DEFAULT_INTERVAL_SECS)
                    .clamp(1, 86400 * 365),
            ),
            ttl: c.min_idle_secs.unwrap_or(DEFAULT_MIN_IDLE_SECS),
            runtime: OnceLock::new(),
            last: Mutex::default(),
            cursor: Mutex::default(),
        }
    }
}
#[path = "cleanup_guard.rs"]
mod guard;
use guard::*;
pub(super) use guard::{local, verify_backlink, verify_registration};

use crate::ports::cleanup::{Budget, END};
fn cancelled() -> bool {
    crate::runtime::shutdown_requested()
}
pub(super) fn remaining(timeout: Duration) -> Result<Duration, WorktreeError> {
    let Some(end) = END.get() else {
        return Ok(timeout);
    };
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() || cancelled() {
        return Err(conflict());
    }
    Ok(timeout.min(left))
}
const MIN_IDLE_SECS_FLOOR: u64 = 60;
const MAX_IDLE_SECS: u64 = 30 * 86400;
pub(super) fn valid_idle(n: u64) -> Result<u64, WorktreeError> {
    if !(MIN_IDLE_SECS_FLOOR..=MAX_IDLE_SECS).contains(&n) {
        return Err(WorktreeError::InvalidInput(
            "min_idle_secs outside 60..=2592000".into(),
        ));
    }
    Ok(n)
}
fn parse_idle<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    valid_idle(u64::deserialize(d)?)
        .map(Some)
        .map_err(serde::de::Error::custom)
}
#[cfg(test)]
#[path = "cleanup_tests.rs"]
mod tests;

include!("cleanup/pruning.rs");

include!("cleanup/inspection.rs");
