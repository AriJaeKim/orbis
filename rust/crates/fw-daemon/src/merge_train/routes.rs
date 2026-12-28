//! HTTP surface of the merge train.
//!
//! - `POST /v1/merge-train/plan`: order candidate PRs that combine without a real conflict.
//! - `POST /v1/merge-train/build`: combine a plan into one unreferenced commit and check it.
//!
//! Optional per-slice file_scope on plan candidates and build ordered_slices.
//! Keep the shared TrainSlice contract intact. A scoped batch must declare every
//! reservation, and the plan carries those reservations into the build request.
//!
//! Both only write loose Git objects. No branch moves and nothing is merged or pushed.
#![forbid(unsafe_code)]

use super::{CheckFailure, MAX_TRAIN_SLICES, SystemGitMergeTree};
use crate::{
    backlog::file_scope::{ConflictPolicy, PathClass, normalize},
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
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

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
    let mut raw = match parse_json_body_with_limit::<Value>(head.body, MAX_BODY_BYTES) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let slices = match route {
        TrainRoute::Plan => "/candidates",
        TrainRoute::Build => "/plan/ordered_slices",
    };
    let scopes = match FileScopes::take(raw.pointer_mut(slices)) {
        Ok(scopes) => scopes,
        Err(response) => return response,
    };
    let invalid = |_| error(400, "invalid_request");
    let result = match route {
        TrainRoute::Plan => serde_json::from_value::<PlanBody>(raw)
            .map_err(invalid)
            .and_then(|body| {
                let repo = repository(body.repo_path)?;
                scopes.check()?;
                answer(watcher.plan_merge_train(&repo, &body.base_sha, &body.candidates))
            }),
        TrainRoute::Build => serde_json::from_value::<BuildBody>(raw)
            .map_err(invalid)
            .and_then(|body| {
                let repo = repository(body.repo_path)?;
                scopes.check()?;
                answer(build(watcher, &repo, &body.plan)).map(|mut value| {
                    value["check"] = json!({"id": CHECK_ID, "scope": "conflict_markers"});
                    value
                })
            }),
    };
    match result {
        Ok(mut value) => {
            scopes.attach(&mut value);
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

#[derive(Default)]
struct FileScopes(BTreeMap<u64, Vec<String>>);

struct Reservation<'a> {
    path: &'a str,
    prefix: Vec<String>,
    class: PathClass,
}

impl<'a> Reservation<'a> {
    fn blocking(path: &'a str) -> Option<Self> {
        let class = ConflictPolicy::trusted_policy().classify(path);
        if class == PathClass::GeneratedArtifact {
            return None;
        }
        // As in backlog admission, a wildcard reserves the whole subtree up
        // to its first wildcard component. "." reserves the repository.
        let prefix = path
            .split('/')
            .take_while(|part| !part.contains(['*', '?', '[', '{']))
            .filter(|part| *part != ".")
            .map(str::to_lowercase)
            .collect();
        Some(Self {
            path,
            prefix,
            class,
        })
    }
}

impl FileScopes {
    /// Strip only the optional field before strict deserialization of the original body.
    fn take(slices: Option<&mut Value>) -> Result<Self, Response> {
        let Some(items) = slices.and_then(Value::as_array_mut) else {
            return Ok(Self::default());
        };
        if !items.iter().any(|item| item.get("file_scope").is_some()) {
            return Ok(Self::default());
        }
        let invalid = || error(400, "invalid_file_scope");
        if items.len() > MAX_TRAIN_SLICES {
            return Err(invalid());
        }
        let mut scopes = BTreeMap::new();
        for item in items {
            let pr = item["pr_number"].as_u64().ok_or_else(invalid)?;
            let raw = item
                .as_object_mut()
                .and_then(|o| o.remove("file_scope"))
                .ok_or_else(invalid)?;
            let paths: Vec<String> = serde_json::from_value(raw).map_err(|_| invalid())?;
            let paths = normalize(&paths).map_err(|_| invalid())?;
            if paths.is_empty() || scopes.insert(pr, paths).is_some() {
                return Err(invalid());
            }
        }
        Ok(Self(scopes))
    }

    fn check(&self) -> Result<(), Response> {
        let mut prior: Vec<(u64, Vec<Reservation<'_>>)> = Vec::new();
        for (&pr_b, paths) in &self.0 {
            let current: Vec<_> = paths
                .iter()
                .filter_map(|path| Reservation::blocking(path))
                .collect();
            for &(pr_a, ref earlier) in &prior {
                let mut conflicts = BTreeMap::new();
                for a in earlier {
                    for b in &current {
                        let (short, long) = if a.prefix.len() <= b.prefix.len() {
                            (a, b)
                        } else {
                            (b, a)
                        };
                        if long.prefix.starts_with(&short.prefix) {
                            conflicts.insert(long.path, long.class);
                        }
                    }
                }
                if !conflicts.is_empty() {
                    let details: Vec<_> = conflicts
                        .iter()
                        .map(|(path, class)| json!({"path":path, "class":class}))
                        .collect();
                    return Err(json_response(
                        409,
                        &sanitize(&json!({
                            "schema_version": SCHEMA_VERSION, "error": {"code":"file_scope_conflict"},
                            "pr_a": pr_a, "pr_b": pr_b, "conflict_source": "file_scope",
                            "conflicting_paths": conflicts.keys().collect::<Vec<_>>(), "conflicts": details,
                        })),
                    ));
                }
            }
            prior.push((pr_b, current));
        }
        Ok(())
    }

    fn attach(&self, report: &mut Value) {
        if let Some(ordered) = report
            .pointer_mut("/plan/ordered_slices")
            .and_then(Value::as_array_mut)
        {
            for slice in ordered {
                if let Some(paths) = slice["pr_number"].as_u64().and_then(|pr| self.0.get(&pr)) {
                    slice["file_scope"] = json!(paths);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ownership_is_per_domain_and_the_compiled_view_is_shared() {
        let first = "docs/catalog/domains/platform-clients-ui.json";
        let other = "docs/catalog/domains/platform-workspace-delivery.json";
        let compiled = "docs/FEATURE_CATALOG.md";
        let batch = |second: &str| {
            FileScopes(BTreeMap::from([
                (1, vec![first.into(), compiled.into()]),
                (2, vec![second.into(), compiled.into()]),
            ]))
        };
        assert!(batch(other).check().is_ok());
        let blocked = batch(first).check().unwrap_err();
        let body: Value = serde_json::from_slice(&blocked.body).unwrap();
        assert_eq!(blocked.status, 409);
        assert_eq!(
            body["conflicts"],
            json!([{"path":first,"class":"implicit_hub_lock"}])
        );
    }
}
