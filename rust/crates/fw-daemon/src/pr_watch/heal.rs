//! CI self-healing for watched PRs: budgeted reruns, advice, guarded repair drafts,
//! and MR1–MR3 metamorphic verification with LTL3 oscillation persistence.
//!
//! A rerun is active only while the daemon submits it. An accepted, timed-out, or
//! post-dispatch failed submission keeps its slot; only a command that never started gets
//! it back. Nothing here merges a PR.
#![forbid(unsafe_code)]

use super::{
    DEFAULT_LOG_BYTES, GhError, MAX_REQUEST_GH_BUDGET, MAX_RUNS_PER_REQUEST, PrRef, PrWatchError,
    PrWatcher, snapshot_from_view,
};
use crate::ci_heal::{
    self, ActiveAttempt, AnchorValidationError, AttemptKind, BudgetDecision, BudgetError,
    BudgetStore, DenialReason, DiagnosticAnchor, Ltl3Verdict, MetamorphicCheckInput,
    MetamorphicReport, MetamorphicViolation, OscillationMonitor, PrBudgetState, RepairDenialReason,
    RepairDraftOutcome, RepairGateContext, RepairPolicyViolation, RepairRequest, TrackedRepoTree,
};
use chrono::{DateTime, Utc};
use fw_core::slot_refill::ProviderGateDecision;
use serde_json::{Value, json};
use std::{path::Path, time::Instant};

/// Candidate CI repair verified against a watched PR's tracked repository tree and MR1–MR3 gates.
#[derive(Debug, Clone, Copy)]
pub struct PrRepairCandidate<'a> {
    pub repo_root: &'a Path,
    pub git_rev: Option<&'a str>,
    pub line_counts: &'a [(&'a str, usize)],
    pub changed_paths: &'a [&'a str],
    pub unified_diff: &'a str,
    pub anchors: &'a [DiagnosticAnchor],
    pub baseline_failing_tests: &'a [&'a str],
    pub post_repair_failing_tests: &'a [&'a str],
}

/// The failed job and the live gates that one repair draft is checked against.
struct RepairContext<'a> {
    head_sha: &'a str,
    raw_log: &'a str,
    job_name: &'a str,
    pacing: ProviderGateDecision,
    /// The repository's live open PR count (`None` fails closed).
    open_pr_count: Option<usize>,
    now: DateTime<Utc>,
}

/// Budget key of one Actions run. A rerun keeps its run id, so a repeat on the same head
/// SHA finds the spent slot.
fn run_job(run: u64) -> String {
    format!("run-{run}")
}

fn active_body(run: u64, attempt: &ActiveAttempt) -> Value {
    json!({
        "status": "active",
        "run_id": run,
        "kind": attempt.kind,
        "started_at": attempt.started_at,
    })
}

fn budget_error(err: BudgetError) -> PrWatchError {
    match err {
        BudgetError::InvalidInput("stale_head_sha") => PrWatchError::new(409, "stale_head_sha"),
        BudgetError::InvalidInput("invalid_state_hash") => {
            PrWatchError::new(400, "invalid_state_hash")
        }
        BudgetError::InvalidInput(_) => PrWatchError::new(409, "missing_head_sha"),
        BudgetError::CapacityReached | BudgetError::PersistenceFailed => {
            PrWatchError::new(503, "ci_heal_budget_unavailable")
        }
    }
}

fn anchor_tree_error(err: AnchorValidationError) -> PrWatchError {
    match err {
        AnchorValidationError::InvalidGitRevision => {
            PrWatchError::new(400, "invalid_git_revision")
        }
        _ => PrWatchError::new(503, "git_tree_unavailable"),
    }
}

fn oscillation_monitor_for(
    persisted: Option<&PrBudgetState>,
) -> Result<OscillationMonitor, PrWatchError> {
    match persisted {
        Some(state) => {
            OscillationMonitor::from_persisted(&state.repair_state_hashes, state.oscillation_halted)
                .map_err(|_| PrWatchError::new(503, "ci_heal_budget_unavailable"))
        }
        None => Ok(OscillationMonitor::new()),
    }
}

impl PrWatcher {
    /// `POST /v1/prs/{id}/ci-rerun`: rerun failed jobs of one run, or of the PR's failing
    /// runs (409 `no_failed_runs` when none). Each run gets one rerun per head SHA. When
    /// every requested run has used it, the answer is 429 `ci_rerun_budget_exhausted`.
    pub fn ci_rerun(&self, id: &str, run_id: Option<u64>) -> Result<Value, PrWatchError> {
        let pr = self.watched_pr(id)?;
        if run_id == Some(0) {
            return Err(PrWatchError::new(400, "invalid_run_id"));
        }
        let now = Utc::now();
        let request_deadline = Instant::now() + MAX_REQUEST_GH_BUDGET;
        // The stored snapshot can be a tick old, and the budget is per head SHA.
        let view = snapshot_from_view(&self.gh.pr_view(&pr)?)?;
        let run_ids = run_id.map_or(view.failed_runs, |run| vec![run]);
        if run_ids.is_empty() {
            return Err(PrWatchError::new(409, "no_failed_runs"));
        }
        let (url, head_sha) = (pr.url(), view.head_sha);
        let budget = &self.ci_heal_budget;
        if budget.observe_head_sha(&url, &head_sha, now).map_err(budget_error)?.stale {
            return Err(PrWatchError::new(409, "stale_head_sha"));
        }
        let mut rerun = Vec::new();
        let mut errors = Vec::new();
        let mut exhausted = 0;
        for run in run_ids.iter().take(MAX_RUNS_PER_REQUEST) {
            if Instant::now() >= request_deadline {
                errors.push(json!({ "run_id": run, "error": "gh_timeout" }));
                break;
            }
            let job = run_job(*run);
            match budget.try_consume_rerun(&url, &head_sha, &job, now).map_err(budget_error)? {
                BudgetDecision::Allowed { .. } => {}
                // A newer head was observed while this request ran.
                BudgetDecision::Denied { reason: DenialReason::StaleHeadSha } => {
                    return Err(PrWatchError::new(409, "stale_head_sha"));
                }
                BudgetDecision::Denied { reason } => {
                    exhausted += 1;
                    errors.push(json!({ "run_id": run, "error": reason }));
                    continue;
                }
            }
            let result = self.gh.rerun_failed(&pr, *run);
            // If settling fails to persist, the slot stays spent, which is the safe side.
            // Only refund when `gh` definitively never started; post-spawn failures may have
            // already reached GitHub.
            let _ = if matches!(result, Err(GhError::Unavailable | GhError::SpawnFailed(_))) {
                budget.refund_rerun(&url, &head_sha, &job, now)
            } else {
                budget.complete_active(&url, &head_sha, &job, AttemptKind::Rerun, now)
            };
            match result {
                Ok(()) => rerun.push(*run),
                Err(GhError::Unavailable) => return Err(GhError::Unavailable.into()),
                Err(err) => errors.push(json!({ "run_id": run, "error": err.code() })),
            }
        }
        if rerun.is_empty() {
            return Err(if exhausted == errors.len() {
                PrWatchError::new(429, "ci_rerun_budget_exhausted")
            } else {
                PrWatchError::new(502, "gh_failed")
            });
        }
        Ok(json!({
            "id": id,
            "url": url,
            "rerun": rerun,
            "errors": errors,
        }))
    }

    /// Draft a repair for a run whose rerun is already spent on the current head SHA.
    /// A run holds at most one repair at a time, so a repeated request reports the active
    /// one instead of spending another of the PR's repair attempts. A rerun still being
    /// submitted is reported the same way: its result is not known yet.
    pub fn draft_exhausted_repair(
        &self,
        id: &str,
        run_id: Option<u64>,
        pacing: ProviderGateDecision,
        open_pr_count: Option<usize>,
        now: DateTime<Utc>,
    ) -> Result<Value, PrWatchError> {
        let pr = self.watched_pr(id)?;
        let view = snapshot_from_view(&self.gh.pr_view(&pr)?)?;
        let missing = PrWatchError::new(409, "no_exhausted_run");
        let budget = self
            .ci_heal_budget
            .state_for(&pr.url())
            .map_err(budget_error)?
            .filter(|state| state.head_sha.eq_ignore_ascii_case(&view.head_sha))
            .ok_or(missing)?;
        let mut spent = run_id.map_or(view.failed_runs, |run| vec![run]);
        spent.retain(|run| budget.job_reruns.contains_key(&run_job(*run)));
        let run = spent
            .iter()
            .copied()
            .find(|run| budget.live_attempt(&run_job(*run)).is_none())
            .or(spent.first().copied())
            .ok_or(missing)?;
        if let Some(active) = budget.live_attempt(&run_job(run)) {
            return Ok(active_body(run, active));
        }
        let log = self.gh.run_log_failed(&pr, run, DEFAULT_LOG_BYTES)?;
        let outcome = self.draft_repair_at(
            &pr,
            RepairContext {
                head_sha: &view.head_sha,
                raw_log: &log.text,
                job_name: &run_job(run),
                pacing,
                open_pr_count,
                now,
            },
        )?;
        let in_flight = RepairDenialReason::BudgetDenied { reason: DenialReason::AttemptInFlight };
        if outcome == (RepairDraftOutcome::Denied { denial: in_flight }) {
            // A concurrent request took the run while this one read the log.
            let latest = self.ci_heal_budget.state_for(&pr.url()).map_err(budget_error)?;
            if let Some(active) = latest.as_ref().and_then(|s| s.live_attempt(&run_job(run))) {
                return Ok(active_body(run, active));
            }
        }
        let mut body = json!(outcome);
        body["run_id"] = json!(run);
        Ok(body)
    }

    /// Advisory CI failure classification and current retry/repair budget state for a watched PR.
    pub fn ci_heal_advise(&self, id: &str, raw_log: &str) -> Result<Value, PrWatchError> {
        let pr = self.watched_pr(id)?;
        let classification = ci_heal::classify_log(raw_log);
        let budget = self.ci_heal_budget.state_for(&pr.url()).map_err(budget_error)?;
        let monitor = oscillation_monitor_for(budget.as_ref())?;
        Ok(json!({
            "id": id,
            "url": pr.url(),
            "classification": classification,
            "budget": budget,
            "limits": self.ci_heal_budget.limits(),
            "ltl3_verdict": monitor.verdict(),
            "oscillation_halted": monitor.is_halted(),
        }))
    }

    /// Advice for the failed-run logs in a [`Self::ci_logs`] body. `None` without any log text or
    /// when the advice itself fails, so it never fails the log request.
    pub fn ci_logs_heal_advice(&self, id: &str, body: &Value) -> Option<Value> {
        let logs: Vec<&str> = body["runs"]
            .as_array()?
            .iter()
            .filter_map(|run| run["log"].as_str())
            .collect();
        let raw_log = logs.join("\n");
        if raw_log.trim().is_empty() {
            return None;
        }
        self.ci_heal_advise(id, &raw_log).ok()
    }

    /// Access the restart-safe CI heal budget store owned by this watcher.
    pub fn ci_heal_budget(&self) -> &BudgetStore {
        &self.ci_heal_budget
    }

    fn watched_pr_and_head(&self, id: &str) -> Result<(PrRef, String), PrWatchError> {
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
            .ok_or(PrWatchError::new(409, "missing_head_sha"))?
            .to_owned();
        Ok((watch.pr.clone(), head_sha))
    }

    /// Draft a bounded, fixed-vocabulary CI repair task packet for a watched PR after
    /// checking ESTOP, provider pacing, the 30-PR open cap, the LTL3 oscillation monitor,
    /// and the per-PR repair budget. `open_pr_count` (`None` fails closed) is required.
    pub fn ci_heal_draft_repair(
        &self,
        id: &str,
        raw_log: &str,
        job_name: &str,
        pacing: ProviderGateDecision,
        open_pr_count: Option<usize>,
        now: DateTime<Utc>,
    ) -> Result<RepairDraftOutcome, PrWatchError> {
        let (pr, head_sha) = self.watched_pr_and_head(id)?;
        self.draft_repair_at(
            &pr,
            RepairContext { head_sha: &head_sha, raw_log, job_name, pacing, open_pr_count, now },
        )
    }

    fn draft_repair_at(
        &self,
        pr: &PrRef,
        context: RepairContext<'_>,
    ) -> Result<RepairDraftOutcome, PrWatchError> {
        let RepairContext { head_sha, raw_log, job_name, pacing, open_pr_count, now } = context;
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
        let pr_url = pr.url();
        let persisted = self.ci_heal_budget.state_for(&pr_url).map_err(budget_error)?;
        let monitor = oscillation_monitor_for(persisted.as_ref())?;
        let req = RepairRequest { pr_url: &pr_url, pr_number: pr.number, head_sha, job_name };
        Ok(ci_heal::draft_repair_packet_guarded(
            &req,
            &ci_heal::classify_log(raw_log),
            &gates,
            &self.ci_heal_budget,
            &monitor,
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

    /// Verify a candidate CI repair against the local repository tree (`git ls-tree`),
    /// MR1–MR3 metamorphic safety gates, and persisted LTL3 failed-repair history.
    /// Failed post-repair states (unresolved test failures, regressions, replays, or
    /// `A -> B -> A` oscillations) are automatically persisted into [`BudgetStore`].
    pub fn ci_heal_verify_repair(
        &self,
        id: &str,
        candidate: &PrRepairCandidate<'_>,
        now: DateTime<Utc>,
    ) -> Result<Result<MetamorphicReport, MetamorphicViolation>, PrWatchError> {
        let (pr, head_sha) = self.watched_pr_and_head(id)?;
        let pr_url = pr.url();
        let git_rev = candidate.git_rev.unwrap_or(&head_sha);
        let tracked_tree = TrackedRepoTree::from_git_repo(candidate.repo_root, git_rev)
            .map_err(anchor_tree_error)?
            .with_line_counts(candidate.line_counts.iter().copied());
        let persisted = self.ci_heal_budget.state_for(&pr_url).map_err(budget_error)?;
        if persisted.as_ref().is_some_and(|s| s.oscillation_halted)
            && !candidate.unified_diff.trim().is_empty()
        {
            let state_hash =
                ci_heal::post_repair_state_hash(candidate.unified_diff, Some(&tracked_tree));
            let _ = self.record_pr_failed_state(&pr_url, &head_sha, &state_hash, now)?;
            return Ok(Err(MetamorphicViolation::Mr2StateOscillation { state_hash }));
        }
        let prior_hashes = persisted
            .map(|s| s.repair_state_hashes)
            .unwrap_or_default();
        let input = MetamorphicCheckInput {
            changed_paths: candidate.changed_paths,
            unified_diff: candidate.unified_diff,
            anchors: candidate.anchors,
            tracked_tree: &tracked_tree,
            prior_failed_state_hashes: &prior_hashes,
            max_changed_files: ci_heal::DEFAULT_MAX_REPAIR_FILES,
            max_diff_lines: ci_heal::DEFAULT_MAX_REPAIR_DIFF_LINES,
            baseline_failing_tests: candidate.baseline_failing_tests,
            post_repair_failing_tests: candidate.post_repair_failing_tests,
        };
        match ci_heal::validate_repair_with_metamorphic_gate(&input) {
            Ok(mut report) => {
                if !candidate.post_repair_failing_tests.is_empty() {
                    report.ltl3_verdict = self.record_pr_failed_state(
                        &pr_url,
                        &head_sha,
                        &report.candidate_state_hash,
                        now,
                    )?;
                }
                Ok(Ok(report))
            }
            Err(violation) => {
                if matches!(
                    &violation,
                    MetamorphicViolation::Mr2IdenticalReplay { .. }
                        | MetamorphicViolation::Mr2StateOscillation { .. }
                        | MetamorphicViolation::Mr3RegressionIntroduced { .. }
                ) {
                    let state_hash = ci_heal::post_repair_state_hash(
                        candidate.unified_diff,
                        Some(&tracked_tree),
                    );
                    let _ = self.record_pr_failed_state(&pr_url, &head_sha, &state_hash, now)?;
                }
                Ok(Err(violation))
            }
        }
    }

    /// Record a failed CI repair diff for a watched PR into the LTL3 oscillation monitor,
    /// projecting post-repair state against `repo_root` when available.
    pub fn ci_heal_record_failed_repair(
        &self,
        id: &str,
        unified_diff: &str,
        repo_root: Option<&Path>,
        now: DateTime<Utc>,
    ) -> Result<Ltl3Verdict, PrWatchError> {
        if unified_diff.trim().is_empty() {
            return Err(PrWatchError::new(400, "empty_repair_diff"));
        }
        let (pr, head_sha) = self.watched_pr_and_head(id)?;
        let tree = match repo_root {
            Some(root) => {
                Some(TrackedRepoTree::from_git_repo(root, &head_sha).map_err(anchor_tree_error)?)
            }
            None => None,
        };
        let state_hash = ci_heal::post_repair_state_hash(unified_diff, tree.as_ref());
        self.record_pr_failed_state(&pr.url(), &head_sha, &state_hash, now)
    }

    fn record_pr_failed_state(
        &self,
        pr_url: &str,
        head_sha: &str,
        state_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<Ltl3Verdict, PrWatchError> {
        if self
            .ci_heal_budget
            .observe_head_sha(pr_url, head_sha, now)
            .map_err(budget_error)?
            .stale
        {
            return Err(PrWatchError::new(409, "stale_head_sha"));
        }
        self.ci_heal_budget
            .record_failed_repair_state(pr_url, head_sha, state_hash, now)
            .map_err(budget_error)
    }
}
