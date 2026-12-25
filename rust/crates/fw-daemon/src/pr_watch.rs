//! Pull-request and CI watch (`/v1/prs`).
//!
//! A watch follows one GitHub pull request through `gh pr view --json ...`. A bounded,
//! non-blocking background tick re-polls watched PRs and pushes a `pr_update` wake into the
//! shared [`WakeInbox`] for the watching thread when checks reach a terminal pass or fail,
//! when conflicts arise, when reviews change, or when the PR merges or closes (which also removes the watch).
//! Failed CI logs and failed-job reruns go through `gh run view --log-failed`,
//! `gh pr checks` and `gh run rerun --failed`. A missing or failing `gh` never panics
//! the daemon: requests answer `gh_unavailable`, background ticks run asynchronously
//! without blocking HTTP traffic, and synchronous `gh` requests are strictly bounded
//! by [`MAX_REQUEST_GH_BUDGET`] and the per-call `gh` timeout.
#![forbid(unsafe_code)]

mod gh;
mod model;
#[cfg(test)]
pub(crate) mod tests;

pub use gh::{GhBackend, GhCli, GhError, GhText};
pub use model::{
    ChecksOverall, ChecksSummary, PrLifecycle, PrRef, PrSnapshot, PrTransition, PrWatchError,
    diff, parse_pr_url, run_id_from_url, snapshot_from_view,
};

use crate::ci_heal::{
    self, BudgetStore, RepairDraftOutcome, RepairGateContext, RepairPolicyViolation, RepairRequest,
};
use crate::merge_train::{self, MergeTrainError, SystemGitMergeTree};
use crate::pr_links::{self, PrLink};
use crate::wake_inbox::{KIND_PR_UPDATE, WakeInbox};
use chrono::{DateTime, Utc};
use fw_contract::merge_train::{MergeTrainPlan, TrainBuildOutcome, TrainSlice};
use fw_core::{slot_refill::ProviderGateDecision, storage::VerifiedDir};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Maximum concurrent watches.
pub const MAX_WATCHES: usize = 64;
/// Maximum watches polled by one background tick (oldest poll first).
pub const MAX_POLLS_PER_TICK: usize = 16;
/// Default background poll interval.
pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(60);
/// Default, minimum and maximum bytes of CI log text returned per request.
pub const DEFAULT_LOG_BYTES: usize = 64 * 1024;
pub const MIN_LOG_BYTES: usize = 1024;
pub const MAX_LOG_BYTES: usize = 256 * 1024;
/// Maximum failed workflow runs fetched or rerun per request.
pub const MAX_RUNS_PER_REQUEST: usize = 3;

const STATE_FILE: &str = "pr_watches.json";
const STATE_VERSION: u32 = 1;
const MAX_STATE_BYTES: usize = 1024 * 1024;
const MAX_REQUEST_GH_BUDGET: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------------------

/// One persisted PR watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrWatch {
    pub id: String,
    pub pr: PrRef,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub last_polled_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_event: Option<PrTransition>,
    #[serde(default)]
    pub snapshot: Option<PrSnapshot>,
}

impl PrWatch {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "url": self.pr.url(),
            "repository": format!("{}/{}", self.pr.owner, self.pr.repo),
            "number": self.pr.number,
            "thread_id": self.thread_id,
            "created_at": self.created_at,
            "last_polled_at": self.last_polled_at,
            "last_error": self.last_error,
            "last_event": self.last_event,
            "snapshot": self.snapshot,
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedState {
    version: u32,
    watches: Vec<PrWatch>,
    /// Older binaries ignore this field and drop it on their next write.
    #[serde(default)]
    links: Vec<PrLink>,
}

/// In-memory mirror of [`PersistedState`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Live {
    watches: Vec<PrWatch>,
    links: Vec<PrLink>,
}

/// Outcome of one background tick (for logs and tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    pub polled: usize,
    pub errors: usize,
    pub wakes: usize,
    pub unwatched: usize,
}

/// Stable watch id for one (PR, thread) pair.
pub fn watch_id(pr: &PrRef, thread_id: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(pr.url().as_bytes());
    hasher.update(b"\n");
    hasher.update(thread_id.unwrap_or_default().as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("pr_{}", &digest[..12])
}

/// PR/CI watcher shared by the HTTP routes and the background tick.
pub struct PrWatcher {
    gh: Arc<dyn GhBackend>,
    inbox: Arc<WakeInbox>,
    dir: Option<VerifiedDir>,
    lock_path: Option<std::path::PathBuf>,
    toggles: Option<crate::toggles::ToggleStore>,
    ci_heal_budget: BudgetStore,
    watches: Mutex<Live>,
    running: AtomicBool,
    last_tick: Mutex<Option<Instant>>,
}

struct TickSlot(Arc<PrWatcher>);

impl Drop for TickSlot {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl PrWatcher {
    /// Create a watcher. With `state_dir`, watches persist in `pr_watches.json` there.
    pub fn new(
        gh: Arc<dyn GhBackend>,
        inbox: Arc<WakeInbox>,
        state_dir: Option<&Path>,
    ) -> io::Result<Self> {
        let (dir, watches) = match state_dir {
            Some(path) => {
                let dir = VerifiedDir::strict(&std::path::absolute(path)?)?;
                let watches = Self::read(&dir)?.unwrap_or_default();
                (Some(dir), watches)
            }
            None => (None, Live::default()),
        };
        let ci_heal_budget = BudgetStore::new(state_dir)?;
        Ok(Self {
            gh,
            inbox,
            dir,
            lock_path: state_dir.map(|p| p.join("pr_watches.lock")),
            toggles: state_dir.map(crate::toggles::ToggleStore::new),
            ci_heal_budget,
            watches: Mutex::new(watches),
            running: AtomicBool::new(false),
            last_tick: Mutex::new(None),
        })
    }

    fn read(dir: &VerifiedDir) -> io::Result<Option<Live>> {
        Ok(match dir.bounded_read(STATE_FILE, MAX_STATE_BYTES) {
            Ok(data) => {
                let state: PersistedState = serde_json::from_slice(&data)
                    .map_err(|_| io::Error::other("invalid pr watch state"))?;
                if state.version != STATE_VERSION
                    || state.watches.len() > MAX_WATCHES
                    || !pr_links::valid(&state.links)
                {
                    return Err(io::Error::other("invalid pr watch state"));
                }
                Some(Live { watches: state.watches, links: state.links })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        })
    }

    // Hold the local mutex first, then the sidecar through atomic replacement.
    // Never retain either guard across a GitHub request.
    fn refresh(&self, live: &mut Live) -> Result<Option<fw_core::storage::SidecarLock>, PrWatchError> {
        let failure = |_| PrWatchError::new(503, "pr_watch_persistence_failed");
        if let (Some(dir), Some(path)) = (&self.dir, &self.lock_path) {
            let guard = crate::storage::store_lock(path).map_err(failure)?;
            // A peer removing the last watch persists an explicit empty list.
            // Keep the last good snapshot if a failed replacement left no file.
            if let Some(rows) = Self::read(dir).map_err(failure)? {
                *live = rows;
            }
            return Ok(Some(guard));
        }
        Ok(None)
    }

    fn snapshot(&self) -> Result<Live, PrWatchError> {
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        Ok(live.clone())
    }

    fn commit(&self, live: &mut Live, next: Live) -> Result<(), PrWatchError> {
        if let Some(dir) = &self.dir {
            let state = PersistedState {
                version: STATE_VERSION,
                watches: next.watches,
                links: next.links,
            };
            let failure = || PrWatchError::new(503, "pr_watch_persistence_failed");
            let bytes = serde_json::to_vec(&state).map_err(|_| failure())?;
            if bytes.len() > MAX_STATE_BYTES {
                return Err(failure());
            }
            dir.atomic_replace(STATE_FILE, &bytes).map_err(|_| failure())?;
            *live = Live { watches: state.watches, links: state.links };
        } else {
            *live = next;
        }
        Ok(())
    }

    /// Number of active watches.
    pub fn len(&self) -> usize {
        self.snapshot()
            .map_or_else(|_| lock(&self.watches).watches.len(), |live| live.watches.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `GET /v1/prs`: active watches plus thread links (which outlive watches).
    pub fn list(&self) -> Value {
        let Live { watches, links } =
            self.snapshot().unwrap_or_else(|_| lock(&self.watches).clone());
        let watching = |link: &PrLink| {
            watches.iter().any(|w| w.pr == link.pr && w.thread_id.as_deref() == Some(&link.thread_id))
        };
        json!({
            "watches": watches.iter().map(PrWatch::to_json).collect::<Vec<_>>(),
            "count": watches.len(),
            "max_watches": MAX_WATCHES,
            "links": links.iter().map(|l| l.to_json(watching(l))).collect::<Vec<_>>(),
            "link_count": links.len(),
            "max_links": pr_links::MAX_LINKS,
        })
    }

    /// `POST /v1/prs/links`: link a PR to a thread without watching it. Idempotent.
    pub fn link(&self, url: &str, thread_id: &str, now: DateTime<Utc>) -> Result<Value, PrWatchError> {
        let pr = parse_pr_url(url)?;
        crate::threads::validate_id(thread_id)
            .map_err(|_| PrWatchError::new(400, "invalid_thread_id"))?;
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let snapshot = next
            .watches
            .iter()
            .find(|w| w.pr == pr && w.thread_id.as_deref() == Some(thread_id))
            .and_then(|w| w.snapshot.clone());
        let created = pr_links::upsert(&mut next.links, &pr, thread_id, &now.to_rfc3339(), snapshot.as_ref(), None)?;
        let id = pr_links::link_id(&pr, thread_id);
        let watching = snapshot.is_some();
        let mut body = next.links.iter().find(|l| l.id == id).map(|l| l.to_json(watching)).unwrap_or_default();
        if created {
            self.commit(&mut live, next)?;
        }
        body["created"] = json!(created);
        Ok(body)
    }

    /// `DELETE /v1/prs/links/{id}`: remove a link. An active watch is left untouched.
    pub fn unlink(&self, id: &str) -> Result<Value, PrWatchError> {
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let index = next.links.iter().position(|l| l.id == id).ok_or(PrWatchError::new(404, "not_found"))?;
        let removed = next.links.remove(index);
        self.commit(&mut live, next)?;
        let mut body = removed.to_json(false);
        body["linked"] = json!(false);
        Ok(body)
    }

    /// `POST /v1/prs/watch`: validate, observe once, and store the watch. Idempotent per
    /// (PR, thread). A PR that is already merged or closed is reported, not stored.
    pub fn watch(
        &self,
        url: &str,
        thread_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Value, PrWatchError> {
        let pr = parse_pr_url(url)?;
        if let Some(thread) = thread_id {
            crate::threads::validate_id(thread)
                .map_err(|_| PrWatchError::new(400, "invalid_thread_id"))?;
        }
        let id = watch_id(&pr, thread_id);
        {
            let watches = self.snapshot()?.watches;
            if let Some(existing) = watches.iter().find(|w| w.id == id) {
                let mut body = existing.to_json();
                body["watching"] = json!(true);
                body["created"] = json!(false);
                return Ok(body);
            }
            if watches.len() >= MAX_WATCHES {
                return Err(PrWatchError::new(409, "watch_limit_reached"));
            }
        }
        let snapshot = snapshot_from_view(&self.gh.pr_view(&pr)?)?;
        let mut watch = PrWatch {
            id: id.clone(),
            pr,
            thread_id: thread_id.map(str::to_owned),
            created_at: now.to_rfc3339(),
            last_polled_at: Some(now.to_rfc3339()),
            last_error: None,
            last_event: None,
            snapshot: Some(snapshot.clone()),
        };
        let stamp = now.to_rfc3339();
        if snapshot.state != PrLifecycle::Open {
            watch.last_event = diff(None, &snapshot).first().copied();
            if let Some(thread) = thread_id {
                let mut live = lock(&self.watches);
                let _guard = self.refresh(&mut live)?;
                let mut next = live.clone();
                pr_links::upsert(&mut next.links, &watch.pr, thread, &stamp, Some(&snapshot), watch.last_event)?;
                self.commit(&mut live, next)?;
            }
            let mut body = watch.to_json();
            body["watching"] = json!(false);
            body["created"] = json!(false);
            return Ok(body);
        }
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        let watches = &live.watches;
        if let Some(existing) = watches.iter().find(|w| w.id == id) {
            let mut body = existing.to_json();
            body["watching"] = json!(true);
            body["created"] = json!(false);
            return Ok(body);
        }
        if watches.len() >= MAX_WATCHES {
            return Err(PrWatchError::new(409, "watch_limit_reached"));
        }
        // Only a new PR consumes capacity. Multiple parent threads may follow the same PR.
        if let Some(store) = &self.toggles {
            let tracked: std::collections::HashSet<_> = watches.iter().map(|w| w.pr.url()).collect();
            if !tracked.contains(&watch.pr.url()) {
                let state = store.load().map_err(|_| PrWatchError::new(503, "engine_settings_unavailable"))?;
                crate::engine_limits_gate::admit_open_pr(&state, Some(tracked.len()))
                    .map_err(|_| PrWatchError::new(409, "open_pr_limit_reached"))?;
            }
        }
        let mut body = watch.to_json();
        let mut next = live.clone();
        // A full link table never blocks a watch; the response reports it.
        body["linked"] = json!(thread_id.is_some_and(|thread| {
            pr_links::upsert(&mut next.links, &watch.pr, thread, &stamp, Some(&snapshot), None).is_ok()
        }));
        next.watches.push(watch);
        self.commit(&mut live, next)?;
        body["watching"] = json!(true);
        body["created"] = json!(true);
        Ok(body)
    }

    /// `DELETE /v1/prs/watch/{id}`.
    pub fn unwatch(&self, id: &str) -> Result<Value, PrWatchError> {
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        let index = live
            .watches
            .iter()
            .position(|w| w.id == id)
            .ok_or(PrWatchError::new(404, "not_found"))?;
        let mut next = live.clone();
        let removed = next.watches.remove(index);
        self.commit(&mut live, next)?;
        if !live.watches.iter().any(|w| w.pr == removed.pr) {
            let _ = self.ci_heal_budget.remove_pr(&removed.pr.url());
        }
        let mut body = removed.to_json();
        body["watching"] = json!(false);
        Ok(body)
    }

    fn watched_pr(&self, id: &str) -> Result<PrRef, PrWatchError> {
        self.snapshot()?
            .watches
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.pr.clone())
            .ok_or(PrWatchError::new(404, "not_found"))
    }

    fn current_failed_runs(&self, pr: &PrRef) -> Result<Vec<u64>, PrWatchError> {
        Ok(snapshot_from_view(&self.gh.pr_view(pr)?)?.failed_runs)
    }

    /// `GET /v1/prs/{id}/ci-logs`: failed-step logs of the PR's failing Actions runs, or the
    /// `gh pr checks` table when no failing run is identifiable. Logs are secret-redacted.
    pub fn ci_logs(
        &self,
        id: &str,
        run_id: Option<u64>,
        max_bytes: Option<usize>,
    ) -> Result<Value, PrWatchError> {
        let pr = self.watched_pr(id)?;
        let max_bytes = max_bytes
            .unwrap_or(DEFAULT_LOG_BYTES)
            .clamp(MIN_LOG_BYTES, MAX_LOG_BYTES);
        let request_deadline = Instant::now() + MAX_REQUEST_GH_BUDGET;
        let run_ids = match run_id {
            Some(0) => return Err(PrWatchError::new(400, "invalid_run_id")),
            Some(run) => vec![run],
            None => self.current_failed_runs(&pr)?,
        };
        if run_ids.is_empty() {
            if Instant::now() >= request_deadline {
                return Err(PrWatchError::new(504, "gh_timeout"));
            }
            let checks = self.gh.pr_checks(&pr, max_bytes)?;
            return Ok(json!({
                "id": id,
                "url": pr.url(),
                "source": "pr_checks",
                "runs": [],
                "checks": crate::worktrees::redact_multiline(&checks.text),
                "truncated": checks.truncated,
            }));
        }
        let take = run_ids.len().min(MAX_RUNS_PER_REQUEST);
        let per_run = (max_bytes / take).max(MIN_LOG_BYTES);
        let mut runs = Vec::new();
        for run in run_ids.iter().take(take) {
            if Instant::now() >= request_deadline {
                runs.push(json!({ "run_id": run, "error": "gh_timeout" }));
                break;
            }
            match self.gh.run_log_failed(&pr, *run, per_run) {
                Ok(out) => runs.push(json!({
                    "run_id": run,
                    "log": crate::worktrees::redact_multiline(&out.text),
                    "classification": ci_heal::classify_log(&out.text),
                    "truncated": out.truncated,
                })),
                Err(GhError::Unavailable) => return Err(GhError::Unavailable.into()),
                Err(err) => runs.push(json!({ "run_id": run, "error": err.code() })),
            }
        }
        Ok(json!({
            "id": id,
            "url": pr.url(),
            "source": "run_log_failed",
            "runs": runs,
            "omitted_runs": run_ids.len() - take,
        }))
    }

    /// `POST /v1/prs/{id}/ci-rerun`: rerun failed jobs of one run, or of the PR's failing
    /// runs (409 `no_failed_runs` when none).
    pub fn ci_rerun(&self, id: &str, run_id: Option<u64>) -> Result<Value, PrWatchError> {
        let pr = self.watched_pr(id)?;
        let request_deadline = Instant::now() + MAX_REQUEST_GH_BUDGET;
        let run_ids = match run_id {
            Some(0) => return Err(PrWatchError::new(400, "invalid_run_id")),
            Some(run) => vec![run],
            None => self.current_failed_runs(&pr)?,
        };
        if run_ids.is_empty() {
            return Err(PrWatchError::new(409, "no_failed_runs"));
        }
        let mut rerun = Vec::new();
        let mut errors = Vec::new();
        for run in run_ids.iter().take(MAX_RUNS_PER_REQUEST) {
            if Instant::now() >= request_deadline {
                errors.push(json!({ "run_id": run, "error": "gh_timeout" }));
                break;
            }
            match self.gh.rerun_failed(&pr, *run) {
                Ok(()) => rerun.push(*run),
                Err(GhError::Unavailable) => return Err(GhError::Unavailable.into()),
                Err(err) => errors.push(json!({ "run_id": run, "error": err.code() })),
            }
        }
        if rerun.is_empty() {
            return Err(PrWatchError::new(502, "gh_failed"));
        }
        Ok(json!({
            "id": id,
            "url": pr.url(),
            "rerun": rerun,
            "errors": errors,
        }))
    }

    /// Advisory CI failure classification and current retry/repair budget state for a watched PR.
    pub fn ci_heal_advise(&self, id: &str, raw_log: &str) -> Result<Value, PrWatchError> {
        let pr = self.watched_pr(id)?;
        let classification = ci_heal::classify_log(raw_log);
        let budget = self
            .ci_heal_budget
            .state_for(&pr.url())
            .map_err(|_| PrWatchError::new(503, "ci_heal_budget_unavailable"))?;
        Ok(json!({
            "id": id,
            "url": pr.url(),
            "classification": classification,
            "budget": budget,
            "limits": self.ci_heal_budget.limits(),
        }))
    }

    /// Access the restart-safe CI heal budget store owned by this watcher.
    pub fn ci_heal_budget(&self) -> &BudgetStore {
        &self.ci_heal_budget
    }

    /// Draft a bounded, fixed-vocabulary CI repair task packet for a watched PR after
    /// checking ESTOP, provider pacing, the 30-PR open cap, and the per-PR repair budget.
    /// `open_pr_count` must be the repository's live open PR count (`None` fails closed).
    pub fn ci_heal_draft_repair(
        &self,
        id: &str,
        raw_log: &str,
        job_name: &str,
        pacing: ProviderGateDecision,
        open_pr_count: Option<usize>,
        now: DateTime<Utc>,
    ) -> Result<RepairDraftOutcome, PrWatchError> {
        let live = self.snapshot()?;
        let watch = live
            .watches
            .iter()
            .find(|w| w.id == id)
            .ok_or(PrWatchError::new(404, "not_found"))?;
        let head_sha = watch
            .snapshot
            .as_ref()
            .map(|s| s.head_sha.as_str())
            .filter(|sha| !sha.is_empty())
            .ok_or(PrWatchError::new(409, "missing_head_sha"))?;
        let toggle_state = match &self.toggles {
            Some(store) => Some(
                store
                    .load()
                    .map_err(|_| PrWatchError::new(503, "engine_settings_unavailable"))?,
            ),
            None => None,
        };
        let state_dir = self.lock_path.as_deref().and_then(Path::parent);
        let gates = RepairGateContext::from_runtime(
            state_dir,
            pacing,
            open_pr_count,
            toggle_state.as_ref(),
        );
        let classification = ci_heal::classify_log(raw_log);
        let pr_url = watch.pr.url();
        let req = RepairRequest {
            pr_url: &pr_url,
            pr_number: watch.pr.number,
            head_sha,
            job_name,
        };
        Ok(ci_heal::draft_repair_packet(
            &req,
            &classification,
            &gates,
            &self.ci_heal_budget,
            now,
        ))
    }

    /// Validate proposed CI repair paths and unified diff against the repair safety policy.
    pub fn ci_heal_validate_repair_diff(
        &self,
        changed_paths: &[&str],
        unified_diff: &str,
    ) -> Result<(), RepairPolicyViolation> {
        ci_heal::repair::validate_repair_diff(changed_paths, unified_diff)
    }

    /// Plan a conflict-free ordered rollup merge train against `base_sha` without mutating
    /// any working checkout.
    pub fn plan_merge_train(
        &self,
        repo_path: &Path,
        base_sha: &str,
        candidates: &[TrainSlice],
    ) -> Result<MergeTrainPlan, PrWatchError> {
        let git = SystemGitMergeTree::default();
        merge_train::plan_train(repo_path, base_sha, candidates, &git).map_err(map_train_err)
    }

    /// Build a candidate rollup commit/tree for `plan`, bisecting and dropping any slice
    /// that fails `check` until the remaining slices pass or none remain.
    pub fn build_merge_train<F>(
        &self,
        repo_path: &Path,
        plan: &MergeTrainPlan,
        check: F,
    ) -> Result<TrainBuildOutcome, PrWatchError>
    where
        F: FnMut(&str, &[TrainSlice]) -> Result<(), String>,
    {
        let git = SystemGitMergeTree::default();
        merge_train::build_rollup(repo_path, plan, &git, check).map_err(map_train_err)
    }

    /// Poll up to [`MAX_POLLS_PER_TICK`] watches (least recently polled first), push one
    /// `pr_update` wake per transition, and drop merged or closed PRs. `gh` runs outside
    /// the watch lock so HTTP requests never wait on it.
    pub fn tick(&self, now: DateTime<Utc>) -> TickReport {
        let failed = || TickReport { errors: 1, ..TickReport::default() };
        let Ok(Live { watches: mut due, .. }) = self.snapshot() else {
            return failed();
        };
        due.sort_by(|a, b| a.last_polled_at.cmp(&b.last_polled_at));
        due.truncate(MAX_POLLS_PER_TICK);
        let mut results = Vec::with_capacity(due.len());
        for original in due {
            let result = self.gh.pr_view(&original.pr).and_then(|v| snapshot_from_view(&v));
            let gh_missing = matches!(result, Err(GhError::Unavailable));
            results.push((original, result));
            if gh_missing {
                break;
            }
        }
        let mut report = TickReport {
            polled: results.len(),
            ..TickReport::default()
        };
        let stamp = now.to_rfc3339();
        let mut live = lock(&self.watches);
        let Ok(_guard) = self.refresh(&mut live) else {
            report.errors += 1;
            return report;
        };
        let mut next = live.clone();
        let Live { watches, links } = &mut next;
        'watch: for (original, result) in results {
            let Some(index) = watches.iter().position(|w| w == &original) else {
                continue; // removed or changed by a peer while polling
            };
            let watch = &mut watches[index];
            watch.last_polled_at = Some(stamp.clone());
            let snapshot = match result {
                Ok(snapshot) => snapshot,
                Err(err) => {
                    watch.last_error = Some(err.code().into());
                    report.errors += 1;
                    continue;
                }
            };
            watch.last_error = None;
            let transitions = diff(watch.snapshot.as_ref(), &snapshot);
            if let Some(thread) = watch.thread_id.as_deref() {
                pr_links::observe(links, &watch.pr, thread, &stamp, &snapshot, transitions.last().copied());
            }
            let ends = transitions.iter().any(|t| t.ends_watch());
            for transition in &transitions {
                watch.last_event = Some(*transition);
                if let Some(thread) = watch.thread_id.as_deref() {
                    if self.inbox.push(
                        thread,
                        KIND_PR_UPDATE,
                        wake_payload(watch, &snapshot, *transition, ends),
                        stamp.clone(),
                    ) == 0 {
                        report.errors += 1;
                        continue 'watch;
                    }
                    report.wakes += 1;
                }
            }
            watch.snapshot = Some(snapshot.clone());
            if ends {
                let _ = self.ci_heal_budget.remove_pr(&watch.pr.url());
                watches.remove(index);
                report.unwatched += 1;
            } else if !snapshot.head_sha.is_empty() {
                let _ = self
                    .ci_heal_budget
                    .observe_head_sha(&watch.pr.url(), &snapshot.head_sha, now);
            }
        }
        // Inbox delivery precedes removal. A failed commit may replay a wake,
        // but cannot silently retire a watch without delivering it.
        if self.commit(&mut live, next).is_err() {
            report.errors += 1;
            report.unwatched = 0;
        }
        report
    }

    /// Return true when a due worker starts; it holds `permit`. Only the worker reads watch state.
    pub fn spawn_tick_if_due(self: &Arc<Self>, interval: Duration, permit: impl Send + 'static) -> bool {
        {
            let mut last = lock(&self.last_tick);
            if last.is_some_and(|at| at.elapsed() < interval) {
                return false;
            }
            *last = Some(Instant::now());
            if self.running.swap(true, Ordering::AcqRel) {
                return false;
            }
        }
        let slot = (TickSlot(Arc::clone(self)), permit);
        thread::Builder::new()
            .name("fw-pr-watch-tick".into())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if !slot.0.0.is_empty() {
                        slot.0.0.tick(Utc::now());
                    }
                }));
                drop(slot);
            })
            .is_ok()
    }
}

fn map_train_err(err: MergeTrainError) -> PrWatchError {
    match err {
        MergeTrainError::InvalidInput(_) => PrWatchError::new(400, "invalid_merge_train_input"),
        MergeTrainError::MissingObject(_) => PrWatchError::new(400, "missing_git_object"),
        MergeTrainError::GitUnavailable => PrWatchError::new(503, "git_unavailable"),
        MergeTrainError::GitTimedOut => PrWatchError::new(504, "git_timeout"),
        MergeTrainError::GitFailed(_) => PrWatchError::new(502, "git_failed"),
    }
}

fn wake_payload(
    watch: &PrWatch,
    snapshot: &PrSnapshot,
    transition: PrTransition,
    unwatched: bool,
) -> Value {
    json!({
        "watch_id": watch.id,
        "event": transition.as_str(),
        "url": watch.pr.url(),
        "repository": format!("{}/{}", watch.pr.owner, watch.pr.repo),
        "number": snapshot.number,
        "title": snapshot.title,
        "state": snapshot.state,
        "head_sha": snapshot.head_sha,
        "checks": snapshot.checks,
        "failed_checks": snapshot.failed_checks,
        "failed_runs": snapshot.failed_runs,
        "review_decision": snapshot.review_decision,
        "reviews": snapshot.reviews,
        "merge_state": snapshot.merge_state,
        "unwatched": unwatched,
    })
}
