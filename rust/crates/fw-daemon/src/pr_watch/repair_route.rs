//! The 429 answer of `POST /v1/prs/{id}/ci-rerun` once every requested run has used its rerun,
//! and the HTTP handlers for `POST /v1/prs/{id}/ci-heal/verify` and
//! `POST /v1/prs/{id}/ci-heal/record-failure`.
#![forbid(unsafe_code)]

use super::{PrRepairCandidate, PrWatchError, PrWatcher};
use crate::{
    ci_heal::DiagnosticAnchor,
    runner::SessionService,
    slot_refill_publisher::live::pacing_gate_with_toggles,
    threads::validate_id,
    toggles::ToggleStore,
    worktrees::{WorktreeError, WorktreeService},
};
use chrono::{DateTime, Utc};
use fw_core::slot_refill::ProviderGateDecision;
use fw_http_proto::{
    Head, MAX_BODY_BYTES, Response, SCHEMA_VERSION, error, json_response,
    parse_json_body_with_limit, sanitize,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

/// Providers that can take a repair packet.
const REPAIR_PROVIDERS: [&str; 3] = ["codex", "claude", "gemini"];

/// The least restrictive pacing across providers that can take the repair. Unreadable
/// settings hold.
fn repair_pacing(status: &Value, toggles: Option<&ToggleStore>) -> ProviderGateDecision {
    let state = match toggles.map(ToggleStore::load).transpose() {
        Ok(state) => state,
        Err(_) => return ProviderGateDecision::Hold,
    };
    let mut modes = json!({"provider_pacing_modes": status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(&mut modes, &Value::Null, state.as_ref());
    let gates = REPAIR_PROVIDERS
        .map(|provider| pacing_gate_with_toggles(status, &modes, state.as_ref(), provider));
    [ProviderGateDecision::Allow, ProviderGateDecision::StepDown]
        .into_iter()
        .find(|gate| gates.contains(gate))
        .unwrap_or(ProviderGateDecision::Hold)
}

pub(crate) fn rerun_exhausted(
    watcher: &PrWatcher,
    id: &str,
    run_id: Option<u64>,
    status: &Value,
    toggles: Option<&ToggleStore>,
    open_pr_count: Option<usize>,
    now: DateTime<Utc>,
) -> Response {
    let pacing = repair_pacing(status, toggles);
    let repair = watcher
        .draft_exhausted_repair(id, run_id, pacing, open_pr_count, now)
        .unwrap_or_else(
            |PrWatchError { code, .. }| json!({"status": "unavailable", "error": code}),
        );
    json_response(
        429,
        &sanitize(&json!({
            "schema_version": SCHEMA_VERSION,
            "error": {"code": "ci_rerun_budget_exhausted"},
            "repair": repair,
        })),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CiHealRoute<'a> {
    Verify(&'a str),
    RecordFailure(&'a str),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CiHealVerifyBody {
    #[serde(default)]
    repo_path: Option<PathBuf>,
    #[serde(default)]
    git_rev: Option<String>,
    #[serde(default)]
    line_counts: BTreeMap<String, usize>,
    changed_paths: Vec<String>,
    unified_diff: String,
    anchors: Vec<DiagnosticAnchor>,
    #[serde(default)]
    baseline_failing_tests: Vec<String>,
    #[serde(default)]
    post_repair_failing_tests: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CiHealRecordFailureBody {
    #[serde(default)]
    repo_path: Option<PathBuf>,
    unified_diff: String,
}

pub(crate) fn respond_ci_heal(
    route: CiHealRoute<'_>,
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    repo_error: fn(WorktreeError) -> Response,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some_and(|query| !query.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let id = match route {
        CiHealRoute::Verify(id) | CiHealRoute::RecordFailure(id) => id,
    };
    if validate_id(id).is_err() {
        return error(400, "invalid_id");
    }
    let Some(watcher) = sessions.and_then(SessionService::pr_watcher) else {
        return error(503, "pr_watch_unavailable");
    };
    let resolve_repo = |requested: Option<PathBuf>| -> Result<PathBuf, Response> {
        let Some(worktrees) = worktrees else {
            return Err(error(503, "worktrees_unavailable"));
        };
        worktrees
            .resolve_repository(requested.as_deref())
            .map(|(_, repo)| repo)
            .map_err(repo_error)
    };

    match route {
        CiHealRoute::Verify(_) => {
            let input: CiHealVerifyBody =
                match parse_json_body_with_limit(head.body, MAX_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            let repo = match resolve_repo(input.repo_path) {
                Ok(r) => r,
                Err(r) => return r,
            };
            let line_counts: Vec<(&str, usize)> = input
                .line_counts
                .iter()
                .map(|(k, &v)| (k.as_str(), v))
                .collect();
            let changed_paths: Vec<&str> = input.changed_paths.iter().map(String::as_str).collect();
            let baseline: Vec<&str> = input
                .baseline_failing_tests
                .iter()
                .map(String::as_str)
                .collect();
            let post_repair: Vec<&str> = input
                .post_repair_failing_tests
                .iter()
                .map(String::as_str)
                .collect();
            let candidate = PrRepairCandidate {
                repo_root: &repo,
                git_rev: input.git_rev.as_deref(),
                line_counts: &line_counts,
                changed_paths: &changed_paths,
                unified_diff: &input.unified_diff,
                anchors: &input.anchors,
                baseline_failing_tests: &baseline,
                post_repair_failing_tests: &post_repair,
            };
            match watcher.ci_heal_verify_repair(id, &candidate, now) {
                Ok(Ok(report)) => json_response(
                    200,
                    &sanitize(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "id": id,
                        "passed": true,
                        "report": report,
                    })),
                ),
                Ok(Err(violation)) => json_response(
                    200,
                    &sanitize(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "id": id,
                        "passed": false,
                        "violation": violation,
                    })),
                ),
                Err(err) => error(err.status, err.code),
            }
        }
        CiHealRoute::RecordFailure(_) => {
            let input: CiHealRecordFailureBody =
                match parse_json_body_with_limit(head.body, MAX_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            let repo = match input.repo_path {
                Some(requested) => match resolve_repo(Some(requested)) {
                    Ok(r) => Some(r),
                    Err(r) => return r,
                },
                None => worktrees
                    .and_then(|wt| wt.resolve_repository(None).ok())
                    .map(|(_, repo)| repo),
            };
            match watcher.ci_heal_record_failed_repair(
                id,
                &input.unified_diff,
                repo.as_deref(),
                now,
            ) {
                Ok(verdict) => json_response(
                    200,
                    &sanitize(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "id": id,
                        "ltl3_verdict": verdict,
                        "oscillation_halted": matches!(verdict, crate::ci_heal::Ltl3Verdict::False),
                    })),
                ),
                Err(err) => error(err.status, err.code),
            }
        }
    }
}
