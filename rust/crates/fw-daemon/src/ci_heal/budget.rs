//! Restart-safe persistent retry and repair budget store for Self-Healing CI.
//!
//! Enforces:
//! - Max 1 rerun per job per head SHA (refused across daemon restarts on the same SHA).
//! - Max 2 repair attempts per PR (persisted across restarts and head-SHA advances).
//! - Automatic cancellation of in-flight attempts and reset of per-SHA rerun counters
//!   whenever a PR's head SHA advances.
#![forbid(unsafe_code)]

use chrono::{DateTime, Utc};
use fw_core::storage::{SidecarLock, VerifiedDir};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

/// Default maximum automatic reruns per CI job per head SHA.
pub const DEFAULT_MAX_RERUNS_PER_JOB_PER_SHA: u32 = 1;
/// Default maximum automated repair attempts per pull request.
pub const DEFAULT_MAX_REPAIRS_PER_PR: u32 = 2;
/// Maximum number of PRs tracked simultaneously in the budget store.
pub const MAX_TRACKED_PRS: usize = 256;
/// Maximum distinct CI jobs tracked per PR for a single head SHA.
pub const MAX_JOBS_PER_PR: usize = 128;

const STATE_FILE: &str = "ci_heal_budget.json";
const LOCK_FILE: &str = "ci_heal_budget.lock";
const STATE_VERSION: u32 = 1;
const MAX_STATE_BYTES: usize = 1024 * 1024;
const MAX_PR_KEY_LEN: usize = 512;
const MAX_SHA_LEN: usize = 64;
const MAX_JOB_NAME_LEN: usize = 256;

/// Configurable retry and repair budget limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetLimits {
    pub max_reruns_per_job_per_sha: u32,
    pub max_repairs_per_pr: u32,
}

impl Default for BudgetLimits {
    fn default() -> Self {
        Self {
            max_reruns_per_job_per_sha: DEFAULT_MAX_RERUNS_PER_JOB_PER_SHA,
            max_repairs_per_pr: DEFAULT_MAX_REPAIRS_PER_PR,
        }
    }
}

/// Kind of bounded self-healing attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptKind {
    Rerun,
    Repair,
}

/// Currently in-flight attempt for a PR, automatically cancelled when `head_sha` advances.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveAttempt {
    pub kind: AttemptKind,
    pub head_sha: String,
    pub job_name: String,
    pub started_at: String,
}

/// Persisted budget state for one PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBudgetState {
    pub pr_key: String,
    pub head_sha: String,
    /// Rerun counts per job name for the current `head_sha`. Cleared when `head_sha` advances.
    #[serde(default)]
    pub job_reruns: BTreeMap<String, u32>,
    /// Cumulative repair attempts across the lifetime of this PR.
    #[serde(default)]
    pub repair_attempts: u32,
    /// Count of active attempts automatically cancelled because `head_sha` advanced.
    #[serde(default)]
    pub cancelled_attempts: u32,
    #[serde(default)]
    pub active_attempt: Option<ActiveAttempt>,
    pub updated_at: String,
}

/// Reason a rerun or repair request was denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialReason {
    RerunBudgetExhausted,
    RepairBudgetExhausted,
    JobLimitReached,
}

/// Outcome of a budget check/consumption request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BudgetDecision {
    Allowed {
        remaining_for_scope: u32,
        cancelled_previous: bool,
    },
    Denied {
        reason: DenialReason,
    },
}

impl BudgetDecision {
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed { .. })
    }
}

/// Outcome of observing a PR's current head SHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadAdvanceReport {
    pub changed: bool,
    pub previous_sha: Option<String>,
    pub new_sha: String,
    pub cancelled_active: bool,
}

/// Budget store error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetError {
    InvalidInput(&'static str),
    PersistenceFailed,
}

impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid_input:{code}"),
            Self::PersistenceFailed => write!(f, "ci_heal_budget_persistence_failed"),
        }
    }
}

impl std::error::Error for BudgetError {}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct PersistedBudget {
    version: u32,
    #[serde(default)]
    prs: BTreeMap<String, PrBudgetState>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn validate_pr_key(pr_key: &str) -> Result<(), BudgetError> {
    if pr_key.is_empty()
        || pr_key.len() > MAX_PR_KEY_LEN
        || pr_key.chars().any(char::is_control)
        || pr_key.trim() != pr_key
    {
        return Err(BudgetError::InvalidInput("invalid_pr_key"));
    }
    Ok(())
}

fn validate_head_sha(head_sha: &str) -> Result<(), BudgetError> {
    if head_sha.is_empty()
        || head_sha.len() > MAX_SHA_LEN
        || !head_sha
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(BudgetError::InvalidInput("invalid_head_sha"));
    }
    Ok(())
}

fn validate_job_name(job_name: &str) -> Result<(), BudgetError> {
    if job_name.is_empty()
        || job_name.len() > MAX_JOB_NAME_LEN
        || job_name.chars().any(char::is_control)
        || job_name.trim() != job_name
    {
        return Err(BudgetError::InvalidInput("invalid_job_name"));
    }
    Ok(())
}

/// Restart-safe persistent retry/repair budget store.
pub struct BudgetStore {
    limits: BudgetLimits,
    dir: Option<VerifiedDir>,
    lock_path: Option<PathBuf>,
    state: Mutex<BTreeMap<String, PrBudgetState>>,
}

impl BudgetStore {
    /// Create a budget store with default limits (1 rerun/job/SHA, 2 repairs/PR).
    pub fn new(state_dir: Option<&Path>) -> io::Result<Self> {
        Self::with_limits(state_dir, BudgetLimits::default())
    }

    /// Create a budget store with explicit limits.
    pub fn with_limits(state_dir: Option<&Path>, limits: BudgetLimits) -> io::Result<Self> {
        let (dir, prs) = match state_dir {
            Some(path) => {
                let dir = VerifiedDir::strict(&std::path::absolute(path)?)?;
                let prs = Self::read(&dir)?.unwrap_or_default();
                (Some(dir), prs)
            }
            None => (None, BTreeMap::new()),
        };
        Ok(Self {
            limits,
            dir,
            lock_path: state_dir.map(|p| p.join(LOCK_FILE)),
            state: Mutex::new(prs),
        })
    }

    pub const fn limits(&self) -> BudgetLimits {
        self.limits
    }

    fn read(dir: &VerifiedDir) -> io::Result<Option<BTreeMap<String, PrBudgetState>>> {
        match dir.bounded_read(STATE_FILE, MAX_STATE_BYTES) {
            Ok(data) => {
                let parsed: PersistedBudget = serde_json::from_slice(&data)
                    .map_err(|_| io::Error::other("invalid ci_heal budget state"))?;
                if parsed.version != STATE_VERSION || parsed.prs.len() > MAX_TRACKED_PRS {
                    return Err(io::Error::other("invalid ci_heal budget state"));
                }
                Ok(Some(parsed.prs))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn refresh(
        &self,
        live: &mut BTreeMap<String, PrBudgetState>,
    ) -> Result<Option<SidecarLock>, BudgetError> {
        if let (Some(dir), Some(path)) = (&self.dir, &self.lock_path) {
            let guard = crate::storage::store_lock(path).map_err(|_| BudgetError::PersistenceFailed)?;
            if let Some(prs) = Self::read(dir).map_err(|_| BudgetError::PersistenceFailed)? {
                *live = prs;
            }
            return Ok(Some(guard));
        }
        Ok(None)
    }

    fn commit(
        &self,
        live: &mut BTreeMap<String, PrBudgetState>,
        next: BTreeMap<String, PrBudgetState>,
    ) -> Result<(), BudgetError> {
        if let Some(dir) = &self.dir {
            let payload = PersistedBudget {
                version: STATE_VERSION,
                prs: next,
            };
            let bytes =
                serde_json::to_vec(&payload).map_err(|_| BudgetError::PersistenceFailed)?;
            if bytes.len() > MAX_STATE_BYTES {
                return Err(BudgetError::PersistenceFailed);
            }
            dir.atomic_replace(STATE_FILE, &bytes)
                .map_err(|_| BudgetError::PersistenceFailed)?;
            *live = payload.prs;
        } else {
            *live = next;
        }
        Ok(())
    }

    fn evict_if_full(prs: &mut BTreeMap<String, PrBudgetState>, incoming_key: &str) {
        if prs.len() < MAX_TRACKED_PRS || prs.contains_key(incoming_key) {
            return;
        }
        if let Some(oldest_key) = prs
            .iter()
            .min_by(|a, b| a.1.updated_at.cmp(&b.1.updated_at))
            .map(|(k, _)| k.clone())
        {
            prs.remove(&oldest_key);
        }
    }

    fn advance_sha_if_needed(entry: &mut PrBudgetState, head_sha: &str, stamp: &str) -> (bool, bool) {
        if entry.head_sha == head_sha {
            return (false, false);
        }
        let cancelled = entry.active_attempt.take().is_some();
        if cancelled {
            entry.cancelled_attempts = entry.cancelled_attempts.saturating_add(1);
        }
        entry.job_reruns.clear();
        entry.head_sha = head_sha.to_owned();
        entry.updated_at = stamp.to_owned();
        (true, cancelled)
    }

    /// Observe the current head SHA of a PR. When `head_sha` advances, any in-flight
    /// attempt is automatically cancelled and per-SHA rerun counters reset.
    pub fn observe_head_sha(
        &self,
        pr_key: &str,
        head_sha: &str,
        now: DateTime<Utc>,
    ) -> Result<HeadAdvanceReport, BudgetError> {
        validate_pr_key(pr_key)?;
        validate_head_sha(head_sha)?;
        let stamp = now.to_rfc3339();
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();

        if let Some(entry) = next.get_mut(pr_key) {
            let previous = entry.head_sha.clone();
            let (changed, cancelled_active) =
                Self::advance_sha_if_needed(entry, head_sha, &stamp);
            if changed {
                self.commit(&mut live, next)?;
            }
            return Ok(HeadAdvanceReport {
                changed,
                previous_sha: Some(previous),
                new_sha: head_sha.to_owned(),
                cancelled_active,
            });
        }

        Self::evict_if_full(&mut next, pr_key);
        next.insert(
            pr_key.to_owned(),
            PrBudgetState {
                pr_key: pr_key.to_owned(),
                head_sha: head_sha.to_owned(),
                job_reruns: BTreeMap::new(),
                repair_attempts: 0,
                cancelled_attempts: 0,
                active_attempt: None,
                updated_at: stamp,
            },
        );
        self.commit(&mut live, next)?;
        Ok(HeadAdvanceReport {
            changed: false,
            previous_sha: None,
            new_sha: head_sha.to_owned(),
            cancelled_active: false,
        })
    }

    /// Attempt to consume one rerun slot for `(pr_key, head_sha, job_name)`.
    /// Persists immediately so a second rerun on the same head SHA is refused even after restart.
    pub fn try_consume_rerun(
        &self,
        pr_key: &str,
        head_sha: &str,
        job_name: &str,
        now: DateTime<Utc>,
    ) -> Result<BudgetDecision, BudgetError> {
        validate_pr_key(pr_key)?;
        validate_head_sha(head_sha)?;
        validate_job_name(job_name)?;
        let stamp = now.to_rfc3339();
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();

        Self::evict_if_full(&mut next, pr_key);
        let entry = next
            .entry(pr_key.to_owned())
            .or_insert_with(|| PrBudgetState {
                pr_key: pr_key.to_owned(),
                head_sha: head_sha.to_owned(),
                job_reruns: BTreeMap::new(),
                repair_attempts: 0,
                cancelled_attempts: 0,
                active_attempt: None,
                updated_at: stamp.clone(),
            });

        let (sha_changed, cancelled_previous) =
            Self::advance_sha_if_needed(entry, head_sha, &stamp);
        let used = entry.job_reruns.get(job_name).copied().unwrap_or(0);
        if used >= self.limits.max_reruns_per_job_per_sha {
            if sha_changed {
                self.commit(&mut live, next)?;
            }
            return Ok(BudgetDecision::Denied {
                reason: DenialReason::RerunBudgetExhausted,
            });
        }
        if entry.job_reruns.len() >= MAX_JOBS_PER_PR && !entry.job_reruns.contains_key(job_name) {
            if sha_changed {
                self.commit(&mut live, next)?;
            }
            return Ok(BudgetDecision::Denied {
                reason: DenialReason::JobLimitReached,
            });
        }

        let new_used = used.saturating_add(1);
        entry.job_reruns.insert(job_name.to_owned(), new_used);
        entry.active_attempt = Some(ActiveAttempt {
            kind: AttemptKind::Rerun,
            head_sha: head_sha.to_owned(),
            job_name: job_name.to_owned(),
            started_at: stamp.clone(),
        });
        entry.updated_at = stamp;
        self.commit(&mut live, next)?;
        Ok(BudgetDecision::Allowed {
            remaining_for_scope: self.limits.max_reruns_per_job_per_sha - new_used,
            cancelled_previous,
        })
    }

    /// Attempt to consume one PR-level repair attempt slot (max 2 per PR by default).
    pub fn try_consume_repair(
        &self,
        pr_key: &str,
        head_sha: &str,
        job_name: &str,
        now: DateTime<Utc>,
    ) -> Result<BudgetDecision, BudgetError> {
        validate_pr_key(pr_key)?;
        validate_head_sha(head_sha)?;
        validate_job_name(job_name)?;
        let stamp = now.to_rfc3339();
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();

        Self::evict_if_full(&mut next, pr_key);
        let entry = next
            .entry(pr_key.to_owned())
            .or_insert_with(|| PrBudgetState {
                pr_key: pr_key.to_owned(),
                head_sha: head_sha.to_owned(),
                job_reruns: BTreeMap::new(),
                repair_attempts: 0,
                cancelled_attempts: 0,
                active_attempt: None,
                updated_at: stamp.clone(),
            });

        let (sha_changed, cancelled_previous) =
            Self::advance_sha_if_needed(entry, head_sha, &stamp);
        if entry.repair_attempts >= self.limits.max_repairs_per_pr {
            if sha_changed {
                self.commit(&mut live, next)?;
            }
            return Ok(BudgetDecision::Denied {
                reason: DenialReason::RepairBudgetExhausted,
            });
        }

        entry.repair_attempts = entry.repair_attempts.saturating_add(1);
        let remaining = self.limits.max_repairs_per_pr - entry.repair_attempts;
        entry.active_attempt = Some(ActiveAttempt {
            kind: AttemptKind::Repair,
            head_sha: head_sha.to_owned(),
            job_name: job_name.to_owned(),
            started_at: stamp.clone(),
        });
        entry.updated_at = stamp;
        self.commit(&mut live, next)?;
        Ok(BudgetDecision::Allowed {
            remaining_for_scope: remaining,
            cancelled_previous,
        })
    }

    /// Mark an in-flight attempt completed if it still matches the current `head_sha`.
    /// Returns `Ok(false)` if the attempt was already cancelled by a head-SHA advance.
    pub fn complete_active(
        &self,
        pr_key: &str,
        head_sha: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, BudgetError> {
        validate_pr_key(pr_key)?;
        validate_head_sha(head_sha)?;
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let Some(entry) = next.get_mut(pr_key) else {
            return Ok(false);
        };
        let matches = entry
            .active_attempt
            .as_ref()
            .is_some_and(|a| a.head_sha == head_sha);
        if !matches {
            return Ok(false);
        }
        entry.active_attempt = None;
        entry.updated_at = now.to_rfc3339();
        self.commit(&mut live, next)?;
        Ok(true)
    }

    /// Inspect persisted state for a PR.
    pub fn state_for(&self, pr_key: &str) -> Result<Option<PrBudgetState>, BudgetError> {
        validate_pr_key(pr_key)?;
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        Ok(live.get(pr_key).cloned())
    }

    /// Remove all budget state for a PR (e.g., when the PR merges or closes).
    pub fn remove_pr(&self, pr_key: &str) -> Result<bool, BudgetError> {
        validate_pr_key(pr_key)?;
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let removed = next.remove(pr_key).is_some();
        if removed {
            self.commit(&mut live, next)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;

    const PR: &str = "https://github.com/acme/widgets/pull/42";
    const SHA_1: &str = "1111111111111111111111111111111111111111";
    const SHA_2: &str = "2222222222222222222222222222222222222222";
    const SHA_3: &str = "3333333333333333333333333333333333333333";

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-25T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn rerun_budget_enforces_once_per_job_per_sha_across_restart() {
        let root = temp_root("ci-heal-rerun-restart");
        let first = BudgetStore::new(Some(&root)).unwrap();

        let d1 = first.try_consume_rerun(PR, SHA_1, "rust-test", now()).unwrap();
        assert_eq!(
            d1,
            BudgetDecision::Allowed {
                remaining_for_scope: 0,
                cancelled_previous: false
            }
        );
        // A different job on the same SHA still gets its own 1 rerun.
        let d_other = first.try_consume_rerun(PR, SHA_1, "clippy", now()).unwrap();
        assert!(d_other.is_allowed());
        drop(first);

        // Reload from disk (simulating daemon restart): second rerun on same SHA MUST be refused.
        let reloaded = BudgetStore::new(Some(&root)).unwrap();
        let d2 = reloaded.try_consume_rerun(PR, SHA_1, "rust-test", now()).unwrap();
        assert_eq!(
            d2,
            BudgetDecision::Denied {
                reason: DenialReason::RerunBudgetExhausted
            }
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn head_sha_advance_cancels_active_attempt_and_resets_rerun_budget() {
        let root = temp_root("ci-heal-head-advance");
        let store = BudgetStore::new(Some(&root)).unwrap();

        assert!(
            store
                .try_consume_rerun(PR, SHA_1, "rust-test", now())
                .unwrap()
                .is_allowed()
        );
        assert_eq!(
            store.try_consume_rerun(PR, SHA_1, "rust-test", now()).unwrap(),
            BudgetDecision::Denied {
                reason: DenialReason::RerunBudgetExhausted
            }
        );

        // Advancing head SHA cancels the in-flight attempt and resets per-SHA reruns.
        let report = store.observe_head_sha(PR, SHA_2, now()).unwrap();
        assert!(report.changed);
        assert_eq!(report.previous_sha.as_deref(), Some(SHA_1));
        assert_eq!(report.new_sha, SHA_2);
        assert!(report.cancelled_active);

        // Stale completion for SHA_1 is ignored.
        assert!(!store.complete_active(PR, SHA_1, now()).unwrap());

        // Reload after restart and confirm SHA_2 gets a fresh rerun slot and cancelled count persisted.
        let reloaded = BudgetStore::new(Some(&root)).unwrap();
        let state = reloaded.state_for(PR).unwrap().unwrap();
        assert_eq!(state.head_sha, SHA_2);
        assert_eq!(state.cancelled_attempts, 1);
        assert!(state.active_attempt.is_none());
        assert!(
            reloaded
                .try_consume_rerun(PR, SHA_2, "rust-test", now())
                .unwrap()
                .is_allowed()
        );
        assert!(reloaded.complete_active(PR, SHA_2, now()).unwrap());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn repair_budget_caps_at_two_per_pr_even_across_sha_advances_and_restarts() {
        let root = temp_root("ci-heal-repair-cap");
        let store = BudgetStore::new(Some(&root)).unwrap();

        assert_eq!(
            store.try_consume_repair(PR, SHA_1, "clippy", now()).unwrap(),
            BudgetDecision::Allowed {
                remaining_for_scope: 1,
                cancelled_previous: false
            }
        );
        // Repair pushes a new commit (SHA_2), automatically cancelling any active attempt.
        assert_eq!(
            store.try_consume_repair(PR, SHA_2, "rust-test", now()).unwrap(),
            BudgetDecision::Allowed {
                remaining_for_scope: 0,
                cancelled_previous: true
            }
        );
        drop(store);

        // Reload across restart and advance to SHA_3: 3rd repair attempt MUST still be denied.
        let reloaded = BudgetStore::new(Some(&root)).unwrap();
        assert_eq!(
            reloaded.try_consume_repair(PR, SHA_3, "rust-test", now()).unwrap(),
            BudgetDecision::Denied {
                reason: DenialReason::RepairBudgetExhausted
            }
        );
        let state = reloaded.state_for(PR).unwrap().unwrap();
        assert_eq!(state.head_sha, SHA_3);
        assert_eq!(state.repair_attempts, 2);
        assert_eq!(state.cancelled_attempts, 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn validates_untrusted_inputs_and_removes_pr_cleanly() {
        let store = BudgetStore::new(None).unwrap();
        assert_eq!(
            store.try_consume_rerun("", SHA_1, "job", now()).unwrap_err(),
            BudgetError::InvalidInput("invalid_pr_key")
        );
        assert_eq!(
            store.try_consume_rerun(PR, "bad sha!", "job", now()).unwrap_err(),
            BudgetError::InvalidInput("invalid_head_sha")
        );
        assert_eq!(
            store.try_consume_rerun(PR, SHA_1, "job\n", now()).unwrap_err(),
            BudgetError::InvalidInput("invalid_job_name")
        );
        assert!(store.try_consume_rerun(PR, SHA_1, "job", now()).unwrap().is_allowed());
        assert!(store.remove_pr(PR).unwrap());
        assert!(!store.remove_pr(PR).unwrap());
        assert!(store.state_for(PR).unwrap().is_none());
    }
}
