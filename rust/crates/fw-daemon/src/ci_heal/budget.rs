//! Restart-safe persistent retry and repair budget store for Self-Healing CI.
//!
//! Enforces:
//! - Max 1 rerun per job per head SHA (refused across daemon restarts on the same SHA).
//! - Max 2 repair attempts per PR (persisted across restarts and head-SHA advances).
//! - Automatic cancellation of in-flight attempts and reset of per-SHA rerun counters
//!   whenever a PR's head SHA advances, while rejecting stale/superseded SHAs without
//!   rewinding `head_sha`.
//! - Concurrent active attempts per PR keyed by job name.
//! - Attempts whose daemon process has died are cleared at startup and by the watch tick.
//!   Their spent rerun and repair counts stay spent.
//! - A job holds at most one live attempt, and only its own kind can complete it.
//! - Fail-closed capacity enforcement at [`MAX_TRACKED_PRS`]. Only idle entries unchanged for
//!   [`STALE_ENTRY_DAYS`] days make room for a new PR.
#![forbid(unsafe_code)]

use super::distill::{RepairCompletion, ResolvedRepairInput, distill_resolved_repair};
use crate::coach_lessons::propose_lesson_in_path;
use crate::execution_journal::Owner;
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
/// Days without a budget change after which an idle entry may be evicted at capacity.
pub const STALE_ENTRY_DAYS: i64 = 30;
/// Maximum distinct CI jobs tracked per PR for a single head SHA.
pub const MAX_JOBS_PER_PR: usize = 128;
/// Maximum superseded SHAs remembered per PR to block stale SHA rewinds.
pub const MAX_SUPERSEDED_SHAS: usize = 32;

const STATE_FILE: &str = "ci_heal_budget.json";
const LOCK_FILE: &str = "ci_heal_budget.lock";
const STATE_VERSION: u32 = 1;
const MAX_STATE_BYTES: usize = 1024 * 1024;
const MAX_PR_KEY_LEN: usize = 512;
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

/// Process that started an attempt. Lets a later daemon tell an orphan from live work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptOwner {
    pub pid: u32,
    #[serde(default)]
    pub start_s: Option<u64>,
}

impl AttemptOwner {
    fn current() -> io::Result<Self> {
        Owner::new().map(|owner| Self { pid: owner.pid, start_s: owner.start_s })
    }

    /// True only when the process is known to have exited or its PID was reused.
    fn gone(&self) -> bool {
        Owner {
            pid: self.pid,
            start_s: self.start_s,
            epoch: String::new(),
            heartbeat_ms: 0,
        }
        .gone()
    }
}

/// Currently in-flight attempt for a job on a PR, automatically cancelled when `head_sha` advances.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveAttempt {
    pub kind: AttemptKind,
    pub head_sha: String,
    pub job_name: String,
    pub started_at: String,
    /// Absent in state written before ownership was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<AttemptOwner>,
}

/// Persisted budget state for one PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrBudgetState {
    pub pr_key: String,
    pub head_sha: String,
    /// Previously seen SHAs superseded by newer head SHAs (prevents stale SHA rewind).
    #[serde(default)]
    pub superseded_shas: Vec<String>,
    /// Rerun counts per job name for the current `head_sha`. Cleared when `head_sha` advances.
    #[serde(default)]
    pub job_reruns: BTreeMap<String, u32>,
    /// Cumulative repair attempts across the lifetime of this PR.
    #[serde(default)]
    pub repair_attempts: u32,
    /// Count of active attempts automatically cancelled because `head_sha` advanced.
    #[serde(default)]
    pub cancelled_attempts: u32,
    /// Count of active attempts cleared because their daemon process died.
    #[serde(default)]
    pub orphaned_attempts: u32,
    /// Concurrent active attempts for the current `head_sha`, keyed by `job_name`.
    #[serde(default)]
    pub active_attempts: BTreeMap<String, ActiveAttempt>,
    /// Prior failed repair state hashes monitored by the LTL3 oscillation detector.
    #[serde(default)]
    pub repair_state_hashes: Vec<String>,
    /// True once an `A -> B -> A` oscillation or identical replay halts further repairs.
    #[serde(default)]
    pub oscillation_halted: bool,
    pub updated_at: String,
}

impl PrBudgetState {
    fn new(pr_key: String, head_sha: String, updated_at: String) -> Self {
        Self {
            pr_key, head_sha,
            superseded_shas: Vec::new(), job_reruns: BTreeMap::new(),
            repair_attempts: 0, cancelled_attempts: 0, orphaned_attempts: 0,
            active_attempts: BTreeMap::new(),
            repair_state_hashes: Vec::new(), oscillation_halted: false,
            updated_at,
        }
    }

    /// The in-flight attempt of `job_name`, unless its daemon process is known to be dead.
    pub(crate) fn live_attempt(&self, job_name: &str) -> Option<&ActiveAttempt> {
        self.active_attempts
            .get(job_name)
            .filter(|attempt| !attempt.owner.as_ref().is_some_and(AttemptOwner::gone))
    }
}

/// Reason a rerun or repair request was denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialReason {
    RerunBudgetExhausted,
    RepairBudgetExhausted,
    StaleHeadSha,
    JobLimitReached,
    /// The job already has a live rerun or repair.
    AttemptInFlight,
    /// Repair loop halted by LTL3 `A -> B -> A` oscillation or identical-state replay.
    OscillationHalted,
}

/// Outcome of a budget check/consumption request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BudgetDecision {
    Allowed {
        remaining_for_scope: u32,
        cancelled_previous: u32,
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
    pub stale: bool,
    pub previous_sha: Option<String>,
    pub new_sha: String,
    pub cancelled_active: u32,
}

/// Budget store error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetError {
    InvalidInput(&'static str),
    CapacityReached,
    PersistenceFailed,
}

impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid_input:{code}"),
            Self::CapacityReached => write!(f, "ci_heal_budget_capacity_reached"),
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

enum ShaAdvance {
    Unchanged,
    Stale,
    Advanced { cancelled: u32 },
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Validate and normalize a PR key (trim whitespace, strip trailing `/`, lowercase).
fn normalize_pr_key(pr_key: &str) -> Result<String, BudgetError> {
    if pr_key.chars().any(char::is_control) {
        return Err(BudgetError::InvalidInput("invalid_pr_key"));
    }
    let trimmed = pr_key.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > MAX_PR_KEY_LEN {
        return Err(BudgetError::InvalidInput("invalid_pr_key"));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Validate a full git commit SHA (ASCII hex) and normalize to lowercase.
fn normalize_head_sha(head_sha: &str) -> Result<String, BudgetError> {
    if !crate::reviews::valid_sha(head_sha) {
        return Err(BudgetError::InvalidInput("invalid_head_sha"));
    }
    Ok(head_sha.to_ascii_lowercase())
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
    owner: AttemptOwner,
    state: Mutex<BTreeMap<String, PrBudgetState>>,
}

impl BudgetStore {
    /// Create a budget store with default limits (1 rerun/job/SHA, 2 repairs/PR).
    pub fn new(state_dir: Option<&Path>) -> io::Result<Self> {
        Self::with_limits(state_dir, BudgetLimits::default())
    }

    /// Create a budget store with explicit limits. Attempts left by a dead daemon are
    /// cleared here. If that write fails, the watch tick retries it.
    pub fn with_limits(state_dir: Option<&Path>, limits: BudgetLimits) -> io::Result<Self> {
        let (dir, abs_path, prs) = match state_dir {
            Some(path) => {
                let abs = std::path::absolute(path)?;
                let dir = VerifiedDir::strict(&abs)?;
                let prs = Self::read(&dir)?.unwrap_or_default();
                (Some(dir), Some(abs), prs)
            }
            None => (None, None, BTreeMap::new()),
        };
        let store = Self {
            limits,
            dir,
            lock_path: abs_path.map(|p| p.join(LOCK_FILE)),
            owner: AttemptOwner::current()?,
            state: Mutex::new(prs),
        };
        let _ = store.reconcile_orphans(Utc::now());
        Ok(store)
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
            let guard =
                crate::storage::store_lock(path).map_err(|_| BudgetError::PersistenceFailed)?;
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

    /// Make room for a new PR by evicting the oldest stale idle entry, or fail closed.
    fn ensure_capacity(
        prs: &mut BTreeMap<String, PrBudgetState>,
        pr_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), BudgetError> {
        if prs.len() < MAX_TRACKED_PRS || prs.contains_key(pr_key) {
            return Ok(());
        }
        let cutoff = now - chrono::Duration::days(STALE_ENTRY_DAYS);
        let stale = prs
            .iter()
            .filter(|(_, entry)| {
                entry
                    .active_attempts
                    .values()
                    .all(|attempt| attempt.owner.as_ref().is_some_and(AttemptOwner::gone))
            })
            .filter_map(|(key, entry)| {
                let updated = DateTime::parse_from_rfc3339(&entry.updated_at).ok()?;
                (updated < cutoff).then(|| (updated, key.clone()))
            })
            .min()
            .ok_or(BudgetError::CapacityReached)?;
        prs.remove(&stale.1);
        Ok(())
    }

    fn advance_sha_if_needed(
        entry: &mut PrBudgetState,
        head_sha: &str,
        stamp: &str,
    ) -> ShaAdvance {
        if entry.head_sha == head_sha {
            return ShaAdvance::Unchanged;
        }
        if entry.superseded_shas.iter().any(|seen| seen == head_sha) {
            return ShaAdvance::Stale;
        }
        let previous = std::mem::replace(&mut entry.head_sha, head_sha.to_owned());
        if !entry.superseded_shas.contains(&previous) {
            while entry.superseded_shas.len() >= MAX_SUPERSEDED_SHAS {
                entry.superseded_shas.remove(0);
            }
            entry.superseded_shas.push(previous);
        }
        let mut orphaned = 0_u32;
        let mut cancelled = 0_u32;
        for attempt in entry.active_attempts.values() {
            if attempt.owner.as_ref().is_some_and(AttemptOwner::gone) {
                orphaned = orphaned.saturating_add(1);
            } else {
                cancelled = cancelled.saturating_add(1);
            }
        }
        entry.active_attempts.clear();
        entry.orphaned_attempts = entry.orphaned_attempts.saturating_add(orphaned);
        entry.cancelled_attempts = entry.cancelled_attempts.saturating_add(cancelled);
        entry.job_reruns.clear();
        entry.updated_at = stamp.to_owned();
        ShaAdvance::Advanced { cancelled }
    }

    /// Observe the current head SHA of a PR. When `head_sha` advances to a new SHA, all
    /// in-flight attempts are automatically cancelled and per-SHA rerun counters reset.
    /// Already-superseded SHAs are rejected as stale without rewinding `head_sha`.
    pub fn observe_head_sha(
        &self,
        pr_key: &str,
        head_sha: &str,
        now: DateTime<Utc>,
    ) -> Result<HeadAdvanceReport, BudgetError> {
        let pr_key = normalize_pr_key(pr_key)?;
        let head_sha = normalize_head_sha(head_sha)?;
        let stamp = now.to_rfc3339();
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();

        if let Some(entry) = next.get_mut(&pr_key) {
            let previous = entry.head_sha.clone();
            return match Self::advance_sha_if_needed(entry, &head_sha, &stamp) {
                ShaAdvance::Unchanged => Ok(HeadAdvanceReport {
                    changed: false,
                    stale: false,
                    previous_sha: Some(previous),
                    new_sha: head_sha,
                    cancelled_active: 0,
                }),
                ShaAdvance::Stale => Ok(HeadAdvanceReport {
                    changed: false,
                    stale: true,
                    previous_sha: Some(previous.clone()),
                    new_sha: previous,
                    cancelled_active: 0,
                }),
                ShaAdvance::Advanced { cancelled } => {
                    self.commit(&mut live, next)?;
                    Ok(HeadAdvanceReport {
                        changed: true,
                        stale: false,
                        previous_sha: Some(previous),
                        new_sha: head_sha,
                        cancelled_active: cancelled,
                    })
                }
            };
        }

        Self::ensure_capacity(&mut next, &pr_key, now)?;
        next.insert(
            pr_key.clone(),
            PrBudgetState::new(pr_key, head_sha.clone(), stamp),
        );
        self.commit(&mut live, next)?;
        Ok(HeadAdvanceReport {
            changed: false,
            stale: false,
            previous_sha: None,
            new_sha: head_sha,
            cancelled_active: 0,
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
        let limit = self.limits.max_reruns_per_job_per_sha;
        self.consume(pr_key, head_sha, job_name, AttemptKind::Rerun, now, |entry| {
            let used = entry.job_reruns.get(job_name).copied().unwrap_or(0);
            if used >= limit {
                return Err(DenialReason::RerunBudgetExhausted);
            }
            if entry.job_reruns.len() >= MAX_JOBS_PER_PR && !entry.job_reruns.contains_key(job_name)
            {
                return Err(DenialReason::JobLimitReached);
            }
            if entry.live_attempt(job_name).is_some() {
                return Err(DenialReason::AttemptInFlight);
            }
            entry.job_reruns.insert(job_name.to_owned(), used + 1);
            Ok(limit - used - 1)
        })
    }

    /// Attempt to consume one PR-level repair attempt slot (max 2 per PR by default).
    /// Denied without spending while the job has a live rerun or repair.
    pub fn try_consume_repair(
        &self,
        pr_key: &str,
        head_sha: &str,
        job_name: &str,
        now: DateTime<Utc>,
    ) -> Result<BudgetDecision, BudgetError> {
        let limit = self.limits.max_repairs_per_pr;
        self.consume(pr_key, head_sha, job_name, AttemptKind::Repair, now, |entry| {
            if entry.live_attempt(job_name).is_some() {
                return Err(DenialReason::AttemptInFlight);
            }
            if entry.oscillation_halted {
                return Err(DenialReason::OscillationHalted);
            }
            if entry.repair_attempts >= limit {
                return Err(DenialReason::RepairBudgetExhausted);
            }
            entry.repair_attempts += 1;
            Ok(limit - entry.repair_attempts)
        })
    }

    /// Shared path of both budgets: check the head SHA, let `spend` take a slot and report
    /// how many remain, then record the active attempt and persist.
    fn consume(
        &self,
        pr_key: &str,
        head_sha: &str,
        job_name: &str,
        kind: AttemptKind,
        now: DateTime<Utc>,
        spend: impl FnOnce(&mut PrBudgetState) -> Result<u32, DenialReason>,
    ) -> Result<BudgetDecision, BudgetError> {
        let pr_key = normalize_pr_key(pr_key)?;
        let head_sha = normalize_head_sha(head_sha)?;
        validate_job_name(job_name)?;
        let stamp = now.to_rfc3339();
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();

        Self::ensure_capacity(&mut next, &pr_key, now)?;
        let entry = next
            .entry(pr_key.clone())
            .or_insert_with(|| PrBudgetState::new(pr_key, head_sha.clone(), stamp.clone()));
        if entry.head_sha != head_sha {
            return Ok(BudgetDecision::Denied { reason: DenialReason::StaleHeadSha });
        }
        let remaining_for_scope = match spend(entry) {
            Ok(remaining) => remaining,
            Err(reason) => return Ok(BudgetDecision::Denied { reason }),
        };
        let replaced = entry.active_attempts.insert(
            job_name.to_owned(),
            ActiveAttempt {
                kind,
                head_sha,
                job_name: job_name.to_owned(),
                started_at: stamp.clone(),
                owner: Some(self.owner.clone()),
            },
        );
        // `spend` refuses a live attempt, so anything replaced here belonged to a dead process.
        if replaced.is_some() {
            entry.orphaned_attempts = entry.orphaned_attempts.saturating_add(1);
        }
        entry.updated_at = stamp;
        self.commit(&mut live, next)?;
        Ok(BudgetDecision::Allowed { remaining_for_scope, cancelled_previous: 0 })
    }

    /// Mark an in-flight attempt completed if it matches `(head_sha, job_name, kind)`.
    /// Returns `Ok(false)` if the attempt was already cancelled by a head-SHA advance, or if
    /// the job's active attempt is of the other kind.
    pub fn complete_active(
        &self,
        pr_key: &str,
        head_sha: &str,
        job_name: &str,
        kind: AttemptKind,
        now: DateTime<Utc>,
    ) -> Result<bool, BudgetError> {
        self.settle(pr_key, head_sha, job_name, kind, false, now, |_| {})
    }

    /// Complete the matching repair before observing the new head. Pass a
    /// JSON lesson path to opt in to post-resolution distillation.
    pub fn complete_repair(
        &self,
        input: &ResolvedRepairInput<'_>,
        lesson_path: Option<&Path>,
        now: DateTime<Utc>,
    ) -> Result<RepairCompletion, BudgetError> {
        let pr = format!(
            "https://github.com/{}/pull/{}",
            input.repo_slug, input.pr_number
        );
        if !self.complete_active(
            &pr,
            input.failing_head_sha,
            input.job_name,
            AttemptKind::Repair,
            now,
        )? {
            return Ok(RepairCompletion::NoActiveAttempt);
        }
        let Some(path) = lesson_path else {
            return Ok(RepairCompletion::Completed);
        };
        Ok(match distill_resolved_repair(input) {
            Ok(Some(req)) => match propose_lesson_in_path(path, &req) {
                Ok(response) => RepairCompletion::Proposed(response.lesson.id),
                Err(err) => RepairCompletion::ProposalRefused(err),
            },
            Ok(None) => RepairCompletion::Completed,
            Err(err) => RepairCompletion::PolicyViolation(err),
        })
    }

    /// Give back the slot of an in-flight rerun owned by this daemon that never reached GitHub.
    /// Returns `Ok(false)` when no matching live rerun owned by this process is active.
    pub fn refund_rerun(
        &self,
        pr_key: &str,
        head_sha: &str,
        job_name: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, BudgetError> {
        self.settle(pr_key, head_sha, job_name, AttemptKind::Rerun, true, now, |entry| {
            if let Some(used) = entry.job_reruns.get_mut(job_name) {
                *used = used.saturating_sub(1);
                if *used == 0 {
                    entry.job_reruns.remove(job_name);
                }
            }
        })
    }

    /// Remove the active attempt matching head SHA, job and kind. `adjust` may change counters.
    #[allow(
        clippy::too_many_arguments,
        reason = "the attempt key, owner check and adjustment are independent inputs"
    )]
    fn settle(
        &self,
        pr_key: &str,
        head_sha: &str,
        job_name: &str,
        kind: AttemptKind,
        require_current_owner: bool,
        now: DateTime<Utc>,
        adjust: impl FnOnce(&mut PrBudgetState),
    ) -> Result<bool, BudgetError> {
        let pr_key = normalize_pr_key(pr_key)?;
        let head_sha = normalize_head_sha(head_sha)?;
        validate_job_name(job_name)?;
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let Some(entry) = next.get_mut(&pr_key) else {
            return Ok(false);
        };
        if entry.head_sha != head_sha {
            return Ok(false);
        }
        let matches = entry.active_attempts.get(job_name).is_some_and(|a| {
            a.head_sha == head_sha
                && a.kind == kind
                && (!require_current_owner
                    || a.owner.as_ref().is_some_and(|o| !o.gone() && o == &self.owner))
        });
        if !matches {
            return Ok(false);
        }
        adjust(entry);
        entry.active_attempts.remove(job_name);
        entry.updated_at = now.to_rfc3339();
        self.commit(&mut live, next)?;
        Ok(true)
    }

    /// Clear active attempts whose owning process is gone and return how many were cleared.
    /// Spent counts are kept: the dead daemon may already have submitted the work.
    pub fn reconcile_orphans(&self, now: DateTime<Utc>) -> Result<u32, BudgetError> {
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let mut cleared = 0_u32;
        for entry in next.values_mut() {
            let before = entry.active_attempts.len();
            entry
                .active_attempts
                .retain(|_, attempt| !attempt.owner.as_ref().is_some_and(AttemptOwner::gone));
            let orphans = u32::try_from(before - entry.active_attempts.len()).unwrap_or(u32::MAX);
            if orphans > 0 {
                entry.orphaned_attempts = entry.orphaned_attempts.saturating_add(orphans);
                entry.updated_at = now.to_rfc3339();
                cleared = cleared.saturating_add(orphans);
            }
        }
        if cleared > 0 {
            self.commit(&mut live, next)?;
        }
        Ok(cleared)
    }

    /// Record a failed repair state hash through the LTL3 Moore oscillation monitor.
    /// Halts further repairs for this PR when `A -> B -> A` oscillation or replay occurs.
    pub fn record_failed_repair_state(
        &self,
        pr_key: &str,
        head_sha: &str,
        state_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<super::metamorphic::Ltl3Verdict, BudgetError> {
        let pr_key = normalize_pr_key(pr_key)?;
        let head_sha = normalize_head_sha(head_sha)?;
        let _ = super::metamorphic::normalize_state_hash(state_hash).map_err(BudgetError::InvalidInput)?;
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        Self::ensure_capacity(&mut next, &pr_key, now)?;
        let stamp = now.to_rfc3339();
        let entry = next
            .entry(pr_key.clone())
            .or_insert_with(|| PrBudgetState::new(pr_key, head_sha.clone(), stamp.clone()));
        if entry.head_sha != head_sha {
            return Err(BudgetError::InvalidInput("stale_head_sha"));
        }
        if entry.oscillation_halted {
            return Ok(super::metamorphic::Ltl3Verdict::False);
        }
        let mut monitor = super::metamorphic::OscillationMonitor::from_failed_history(&entry.repair_state_hashes)
            .map_err(BudgetError::InvalidInput)?;
        let verdict = monitor.record_failed_state(state_hash).map_err(BudgetError::InvalidInput)?;
        entry.repair_state_hashes = monitor.seen_failed_states().to_vec();
        if monitor.is_halted() {
            entry.oscillation_halted = true;
        }
        entry.updated_at = stamp;
        self.commit(&mut live, next)?;
        Ok(verdict)
    }

    /// Inspect persisted state for a PR.
    pub fn state_for(&self, pr_key: &str) -> Result<Option<PrBudgetState>, BudgetError> {
        let pr_key = normalize_pr_key(pr_key)?;
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        Ok(live.get(&pr_key).cloned())
    }

    /// Remove all budget state for a PR (e.g., when the PR merges or closes).
    pub fn remove_pr(&self, pr_key: &str) -> Result<bool, BudgetError> {
        let pr_key = normalize_pr_key(pr_key)?;
        let mut live = lock(&self.state);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let removed = next.remove(&pr_key).is_some();
        if removed {
            self.commit(&mut live, next)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests;
