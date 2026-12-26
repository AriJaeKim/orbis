//! HTTP surface of the merge train.
//!
//! - `POST /v1/merge-train/plan`: order candidate PRs that combine without a real conflict.
//! - `POST /v1/merge-train/build`: combine a plan into one unreferenced commit and check it.
//!
//! Both only write loose Git objects. No branch moves and nothing is merged or pushed.
#![forbid(unsafe_code)]

use super::{CheckFailure, SystemGitMergeTree};
use crate::{
    pr_watch::{PrWatchError, PrWatcher},
    runner::SessionService,
    worktrees::{WorktreeError, WorktreeService},
};
use fw_contract::merge_train::{MergeTrainPlan, TrainSlice};
use fw_http_proto::{
    Head, MAX_BODY_BYTES, Response, SCHEMA_VERSION, error, json_response,
    parse_json_body_with_limit, sanitize,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The one check a build runs. It is not CI: the combined commit still needs its own run.
const CHECK_ID: &str = "merge_train.conflict_marker_check.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrainRoute {
    Plan,
    Build,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanBody {
    #[serde(default)]
    repo_path: Option<PathBuf>,
    base_sha: String,
    candidates: Vec<TrainSlice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildBody {
    #[serde(default)]
    repo_path: Option<PathBuf>,
    plan: MergeTrainPlan,
}

/// `repo_error` maps a refused `repo_path` the same way the worktree routes do.
pub(crate) fn respond(
    route: TrainRoute,
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    repo_error: fn(WorktreeError) -> Response,
) -> Response {
    if head.query.is_some_and(|query| !query.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(watcher) = sessions.and_then(SessionService::pr_watcher) else {
        return error(503, "pr_watch_unavailable");
    };
    let Some(worktrees) = worktrees else {
        return error(503, "worktrees_unavailable");
    };
    let repository = |requested: Option<PathBuf>| {
        worktrees
            .resolve_repository(requested.as_deref())
            .map(|(_, repo)| repo)
            .map_err(repo_error)
    };
    let result = match route {
        TrainRoute::Plan => parse_json_body_with_limit::<PlanBody>(head.body, MAX_BODY_BYTES)
            .and_then(|body| {
                let repo = repository(body.repo_path)?;
                answer(watcher.plan_merge_train(&repo, &body.base_sha, &body.candidates))
            }),
        TrainRoute::Build => parse_json_body_with_limit::<BuildBody>(head.body, MAX_BODY_BYTES)
            .and_then(|body| {
                let repo = repository(body.repo_path)?;
                answer(build(watcher, &repo, &body.plan)).map(|mut value| {
                    value["check"] = json!({"id": CHECK_ID, "scope": "conflict_markers"});
                    value
                })
            }),
    };
    match result {
        Ok(mut value) => {
            value["schema_version"] = json!(SCHEMA_VERSION);
            json_response(200, &sanitize(&value))
        }
        Err(response) => response,
    }
}

fn answer<T: Serialize>(result: Result<T, PrWatchError>) -> Result<Value, Response> {
    result
        .map(|report| json!(report))
        .map_err(|err| error(err.status, err.code))
}

fn build(
    watcher: &PrWatcher,
    repo: &Path,
    plan: &MergeTrainPlan,
) -> Result<super::TrainBuildReport, PrWatchError> {
    let git = SystemGitMergeTree::default();
    watcher.build_merge_train(repo, plan, |commit, _slices| {
        match git.conflict_markers(repo, &plan.base_sha, commit) {
            Ok(None) => Ok(()),
            Ok(Some(found)) => Err(CheckFailure::Failed(found)),
            Err(err) => Err(CheckFailure::Infrastructure(err)),
        }
    })
}
