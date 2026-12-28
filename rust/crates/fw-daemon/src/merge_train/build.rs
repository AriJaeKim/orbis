//! Rollup Merge Train builder: checks the combined tree and drops the slices that break it.
#![forbid(unsafe_code)]

use super::{
    GitMergeTreeOps, MAX_TRAIN_SLICES, MergeTrainError, MergeTreeOutcome, RegenerationStep,
    bisect::Checker, generated::regeneration_steps, normalize_oid, plan::admit_slices,
};
use fw_contract::merge_train::{
    DroppedTrainSlice, MergeTrainPlan, TrainBuildOutcome, TrainBuildStatus, TrainDropReason,
    TrainSlice,
};
use serde::Serialize;
use std::{collections::BTreeSet, path::Path};

/// Maximum bisection rounds allowed per rollup build (bounded by train capacity).
pub const MAX_BISECT_ROUNDS: u32 = MAX_TRAIN_SLICES as u32;
const MAX_FAILURE_DETAIL_CHARS: usize = 240;

/// Why a rollup check did not pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckFailure {
    /// The checked tree is bad. The slice that made it bad gets dropped.
    Failed(String),
    /// The check itself could not run. The build stops and no slice is blamed.
    Infrastructure(MergeTrainError),
}

impl From<&str> for CheckFailure {
    fn from(detail: &str) -> Self {
        Self::Failed(detail.to_owned())
    }
}

/// A build outcome plus the generators to run once over the finished rollup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrainBuildReport {
    pub outcome: TrainBuildOutcome,
    /// Unquoted paths from conflicts encountered while assembling this rollup.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub conflicting_paths: BTreeSet<String>,
    pub regenerate: Vec<RegenerationStep>,
}

/// One slice merged onto everything before it, as an unreferenced virtual commit.
#[derive(Debug, Clone)]
pub(super) struct Step {
    pub(super) slice: TrainSlice,
    pub(super) commit_sha: String,
    tree_oid: String,
    generated_paths: BTreeSet<String>,
}

fn sanitize_detail(detail: &str) -> String {
    let cleaned: String = detail
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_FAILURE_DETAIL_CHARS)
        .collect();
    if cleaned.is_empty() {
        "rollup check failed".to_owned()
    } else {
        cleaned
    }
}

/// Merge `slices` one by one on top of `chain` (or `base_sha` when it is empty) using only
/// non-mutating `git merge-tree --write-tree` and `git commit-tree`. Slices that conflict go
/// to `dropped`.
pub(super) fn extend_chain(
    repo_path: &Path,
    base_sha: &str,
    mut chain: Vec<Step>,
    slices: &[TrainSlice],
    git: &dyn GitMergeTreeOps,
    dropped: &mut Vec<DroppedTrainSlice>,
    conflicting_paths: &mut BTreeSet<String>,
) -> Result<Vec<Step>, MergeTrainError> {
    for slice in slices {
        let parent = chain.last().map_or(base_sha, |step| &step.commit_sha);
        let (tree_oid, generated_paths) =
            match git.merge_tree(repo_path, parent, &slice.head_sha, None)? {
                MergeTreeOutcome::Clean { tree_oid } => (tree_oid, BTreeSet::new()),
                MergeTreeOutcome::GeneratedOnly {
                    tree_oid,
                    generated_paths,
                } => (tree_oid, generated_paths),
                MergeTreeOutcome::Conflict { detail, paths } => {
                    conflicting_paths.extend(paths);
                    dropped.push(DroppedTrainSlice {
                        slice: slice.clone(),
                        reason: TrainDropReason::RollupMergeConflict { detail },
                    });
                    continue;
                }
            };
        let msg = format!("rollup build slice #{}", slice.pr_number);
        let commit_sha = git.commit_tree(repo_path, &tree_oid, &[parent, &slice.head_sha], &msg)?;
        chain.push(Step {
            slice: slice.clone(),
            commit_sha,
            tree_oid,
            generated_paths,
        });
    }
    Ok(chain)
}

/// Build a candidate rollup commit/tree across `plan.ordered_slices` and verify it with
/// `check`. When the combined check fails, isolate the offending slice, drop it with
/// [`TrainDropReason::CheckFailed`], and rebuild from that point until the combined rollup
/// passes or no slices remain.
///
/// `check` receives a virtual commit and the slices in it, may run on several threads at
/// once, and must depend only on that commit because verdicts are reused.
pub fn build_rollup<F>(
    repo_path: &Path,
    plan: &MergeTrainPlan,
    git: &dyn GitMergeTreeOps,
    check: F,
) -> Result<TrainBuildReport, MergeTrainError>
where
    F: Fn(&str, &[TrainSlice]) -> Result<(), CheckFailure> + Sync,
{
    let base_sha = normalize_oid(&plan.base_sha)?;
    let mut dropped = plan.dropped.clone();
    let slices = admit_slices(&plan.ordered_slices, &mut dropped);
    let mut conflicting_paths = BTreeSet::new();
    let mut chain = extend_chain(
        repo_path, &base_sha, Vec::new(), &slices, git, &mut dropped, &mut conflicting_paths,
    )?;
    let mut checker = Checker::new(repo_path, &base_sha, git, &check);
    let mut bisect_rounds: u32 = 0;

    let status = loop {
        if chain.is_empty() {
            break TrainBuildStatus::Empty;
        }
        let Err(failure) = checker.run_one(&chain)? else {
            break TrainBuildStatus::Passed;
        };
        // Before bisecting, verify `base_sha` itself so a broken base does not falsely drop
        // every slice as `CheckFailed`. Later rounds reuse the verdict.
        if checker.run_one(&[])?.is_err() {
            break TrainBuildStatus::BaseCheckFailed;
        }
        if bisect_rounds >= MAX_BISECT_ROUNDS {
            dropped.extend(chain.drain(..).map(|step| DroppedTrainSlice {
                slice: step.slice,
                reason: TrainDropReason::BisectLimitReached,
            }));
            break TrainBuildStatus::Failed;
        }
        bisect_rounds += 1;
        let culprit = checker.find_culprit(&chain, failure)?;
        let mut tail = chain
            .split_off(culprit.index)
            .into_iter()
            .map(|step| step.slice);
        dropped.extend(tail.next().map(|slice| DroppedTrainSlice {
            slice,
            reason: TrainDropReason::CheckFailed {
                detail: sanitize_detail(&culprit.detail),
            },
        }));
        let rest: Vec<TrainSlice> = tail.collect();
        chain = extend_chain(
            repo_path, &base_sha, chain, &rest, git, &mut dropped, &mut conflicting_paths,
        )?;
    };

    if status != TrainBuildStatus::Passed {
        chain.clear();
    }
    let stale: BTreeSet<String> = chain
        .iter()
        .flat_map(|step| step.generated_paths.iter().cloned())
        .collect();
    let rollup = chain.last().cloned();
    Ok(TrainBuildReport {
        conflicting_paths,
        regenerate: regeneration_steps(&stale),
        outcome: TrainBuildOutcome {
            status,
            rollup_commit_sha: rollup.as_ref().map(|step| step.commit_sha.clone()),
            rollup_tree_oid: rollup.map(|step| step.tree_oid),
            included_slices: chain.into_iter().map(|step| step.slice).collect(),
            dropped_slices: dropped,
            checks_run: checker.checks_run,
            bisect_rounds,
            base_sha: base_sha.clone(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge_train::{
        SystemGitMergeTree, plan_train,
        test_repo::{TempDir, commit_branch_change, init_base_repo, run_git},
    };

    fn make_slice(pr_number: u64, head_sha: String) -> TrainSlice {
        TrainSlice {
            pr_number,
            pr_url: format!("https://github.com/example/orbis/pull/{pr_number}"),
            head_sha,
            title: format!("PR #{pr_number}"),
            priority: pr_number as u32,
        }
    }

    #[test]
    fn one_bad_slice_in_five_is_bisected_dropped_and_remaining_four_pass() {
        let dir = TempDir::new().unwrap();
        let base_sha = init_base_repo(dir.path());
        let mut candidates = Vec::new();
        for pr in 1..=5u64 {
            let content = if pr == 4 { "BROKEN\n" } else { "OK\n" };
            let sha = commit_branch_change(
                dir.path(),
                &base_sha,
                &format!("pr-{pr}"),
                &format!("slice_{pr}.txt"),
                content,
            );
            candidates.push(make_slice(pr, sha));
        }

        let git = SystemGitMergeTree::default();
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap().plan;
        assert_eq!(plan.ordered_slices.len(), 5);

        // Verify by reading the actual virtual rollup commit via `git show` (still non-mutating).
        let repo_path = dir.path().to_path_buf();
        let outcome = build_rollup(&repo_path, &plan, &git, |commit_sha, slices| {
            for s in slices {
                let path = format!("{commit_sha}:slice_{}.txt", s.pr_number);
                let body = run_git(&repo_path, &["show", &path]);
                if body.contains("BROKEN") {
                    return Err(CheckFailure::Failed(format!("slice_{} failed check", s.pr_number)));
                }
            }
            Ok(())
        })
        .unwrap()
        .outcome;

        assert_eq!(outcome.status, TrainBuildStatus::Passed);
        let included_prs: Vec<u64> = outcome.included_slices.iter().map(|s| s.pr_number).collect();
        assert_eq!(included_prs, vec![1, 2, 3, 5]);
        assert_eq!(outcome.dropped_slices.len(), 1);
        assert_eq!(outcome.dropped_slices[0].slice.pr_number, 4);
        assert!(matches!(
            outcome.dropped_slices[0].reason,
            TrainDropReason::CheckFailed { .. }
        ));
        assert!(outcome.rollup_commit_sha.is_some());
        assert!(outcome.rollup_tree_oid.is_some());
        assert_eq!(outcome.bisect_rounds, 1);
        assert_eq!(run_git(dir.path(), &["rev-parse", "HEAD"]), base_sha);
        assert!(run_git(dir.path(), &["status", "--porcelain"]).is_empty());
    }

    #[test]
    fn two_bad_slices_in_four_drops_both_and_passes_with_two() {
        let dir = TempDir::new().unwrap();
        let base_sha = init_base_repo(dir.path());
        let mut candidates = Vec::new();
        for pr in 10..=13u64 {
            let sha = commit_branch_change(
                dir.path(),
                &base_sha,
                &format!("pr-{pr}"),
                &format!("f_{pr}.txt"),
                "ok\n",
            );
            candidates.push(make_slice(pr, sha));
        }
        let git = SystemGitMergeTree::default();
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap().plan;

        let outcome = build_rollup(dir.path(), &plan, &git, |_commit, slices| {
            if slices.iter().any(|s| s.pr_number == 11) {
                return Err("pr 11 failed".into());
            }
            if slices.iter().any(|s| s.pr_number == 13) {
                return Err("pr 13 failed".into());
            }
            Ok(())
        })
        .unwrap()
        .outcome;

        assert_eq!(outcome.status, TrainBuildStatus::Passed);
        let included: Vec<u64> = outcome.included_slices.iter().map(|s| s.pr_number).collect();
        assert_eq!(included, vec![10, 12]);
        let dropped: Vec<u64> = outcome
            .dropped_slices
            .iter()
            .map(|d| d.slice.pr_number)
            .collect();
        assert_eq!(dropped, vec![11, 13]);
        assert_eq!(outcome.bisect_rounds, 2);
    }

    #[test]
    fn all_failing_slices_returns_empty_outcome() {
        let dir = TempDir::new().unwrap();
        let base_sha = init_base_repo(dir.path());
        let sha1 = commit_branch_change(dir.path(), &base_sha, "pr-1", "a.txt", "a\n");
        let sha2 = commit_branch_change(dir.path(), &base_sha, "pr-2", "b.txt", "b\n");
        let git = SystemGitMergeTree::default();
        let plan = plan_train(
            dir.path(),
            &base_sha,
            &[make_slice(1, sha1), make_slice(2, sha2)],
            &git,
        )
        .unwrap()
        .plan;

        let outcome = build_rollup(dir.path(), &plan, &git, |_commit, slices| {
            if slices.is_empty() {
                Ok(())
            } else {
                Err("slice fails".into())
            }
        })
        .unwrap()
        .outcome;

        assert_eq!(outcome.status, TrainBuildStatus::Empty);
        assert!(outcome.included_slices.is_empty());
        assert_eq!(outcome.dropped_slices.len(), 2);
        assert!(outcome.rollup_commit_sha.is_none());
    }

    #[test]
    fn broken_base_returns_base_check_failed_without_dropping_slices() {
        let dir = TempDir::new().unwrap();
        let base_sha = init_base_repo(dir.path());
        let sha1 = commit_branch_change(dir.path(), &base_sha, "pr-1", "a.txt", "a\n");
        let sha2 = commit_branch_change(dir.path(), &base_sha, "pr-2", "b.txt", "b\n");
        let git = SystemGitMergeTree::default();
        let plan = plan_train(
            dir.path(),
            &base_sha,
            &[make_slice(1, sha1), make_slice(2, sha2)],
            &git,
        )
        .unwrap()
        .plan;

        let outcome = build_rollup(dir.path(), &plan, &git, |_commit, _slices| {
            Err("base environment broken".into())
        })
        .unwrap()
        .outcome;

        assert_eq!(outcome.status, TrainBuildStatus::BaseCheckFailed);
        assert!(outcome.included_slices.is_empty());
        assert!(outcome.dropped_slices.is_empty());
        assert_eq!(outcome.bisect_rounds, 0);
        assert_eq!(outcome.checks_run, 2);
    }
}
