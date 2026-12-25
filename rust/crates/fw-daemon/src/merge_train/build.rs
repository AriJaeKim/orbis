//! Rollup Merge Train builder with automatic binary-search bisection of offending slices.
#![forbid(unsafe_code)]

use super::{
    GitMergeTreeOps, MAX_TRAIN_SLICES, MergeTrainError, MergeTreeOutcome, normalize_oid,
};
use fw_contract::merge_train::{
    DroppedTrainSlice, MergeTrainPlan, TrainBuildOutcome, TrainBuildStatus, TrainDropReason,
    TrainSlice,
};
use std::path::Path;

/// Maximum bisection rounds allowed per rollup build (bounded by train capacity).
pub const MAX_BISECT_ROUNDS: u32 = MAX_TRAIN_SLICES as u32;
const MAX_FAILURE_DETAIL_CHARS: usize = 240;

struct MaterializedRollup {
    included: Vec<TrainSlice>,
    dropped: Vec<DroppedTrainSlice>,
    commit_sha: Option<String>,
    tree_oid: Option<String>,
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

/// Materialize an unreferenced virtual rollup commit/tree across `slices` using only
/// non-mutating `git merge-tree --write-tree` and `git commit-tree`.
fn materialize_rollup(
    repo_path: &Path,
    base_sha: &str,
    slices: &[TrainSlice],
    git: &dyn GitMergeTreeOps,
) -> Result<MaterializedRollup, MergeTrainError> {
    let mut current_commit = base_sha.to_owned();
    let mut current_tree: Option<String> = None;
    let mut included = Vec::with_capacity(slices.len());
    let mut dropped = Vec::new();

    for slice in slices {
        let head_sha = match normalize_oid(&slice.head_sha) {
            Ok(sha) => sha,
            Err(_) => {
                dropped.push(DroppedTrainSlice {
                    slice: slice.clone(),
                    reason: TrainDropReason::InvalidSlice {
                        detail: "invalid_head_sha".to_owned(),
                    },
                });
                continue;
            }
        };
        match git.merge_tree(repo_path, &current_commit, &head_sha, None)? {
            MergeTreeOutcome::Clean { tree_oid } => {
                let msg = format!("rollup build slice #{}", slice.pr_number);
                let next_commit = git.commit_tree(
                    repo_path,
                    &tree_oid,
                    &[&current_commit, &head_sha],
                    &msg,
                )?;
                current_commit = next_commit;
                current_tree = Some(tree_oid);
                included.push(slice.clone());
            }
            MergeTreeOutcome::Conflict { detail } => {
                dropped.push(DroppedTrainSlice {
                    slice: slice.clone(),
                    reason: TrainDropReason::RollupMergeConflict { detail },
                });
            }
        }
    }

    let commit_sha = if included.is_empty() {
        None
    } else {
        Some(current_commit)
    };
    Ok(MaterializedRollup {
        included,
        dropped,
        commit_sha,
        tree_oid: current_tree,
    })
}

/// Binary-search to isolate the first offending slice in `slices` whose addition causes
/// `check` to fail. Handles both standalone failing slices and interaction failures in
/// `O(log N)` check invocations.
fn bisect_culprit<F>(
    repo_path: &Path,
    base_sha: &str,
    slices: &[TrainSlice],
    initial_failure: &str,
    git: &dyn GitMergeTreeOps,
    check: &mut F,
    checks_run: &mut u32,
) -> Result<(usize, String), MergeTrainError>
where
    F: FnMut(&str, &[TrainSlice]) -> Result<(), String>,
{
    let mut low: usize = 0;
    let mut high: usize = slices.len();
    let mut last_failure = initial_failure.to_owned();

    while high - low > 1 {
        let mid = low + (high - low) / 2;
        let candidate = &slices[..mid];
        let mat = materialize_rollup(repo_path, base_sha, candidate, git)?;
        let Some(commit_sha) = mat.commit_sha else {
            // If prefix could not materialize, narrow into it.
            high = mid;
            continue;
        };
        *checks_run = checks_run.saturating_add(1);
        match check(&commit_sha, &mat.included) {
            Ok(()) => {
                // Prefix `[..mid]` is clean, so the offending slice lies in `[mid..high]`.
                low = mid;
            }
            Err(err) => {
                last_failure = err;
                high = mid;
            }
        }
    }

    Ok((low, sanitize_detail(&last_failure)))
}

/// Build a candidate rollup commit/tree across `plan.ordered_slices` and verify it with
/// `check`. When the combined check fails, bisect to isolate the offending slice, drop it
/// with [`TrainDropReason::CheckFailed`], and rebuild the remaining slices until the
/// combined rollup passes or no slices remain.
pub fn build_rollup<F>(
    repo_path: &Path,
    plan: &MergeTrainPlan,
    git: &dyn GitMergeTreeOps,
    mut check: F,
) -> Result<TrainBuildOutcome, MergeTrainError>
where
    F: FnMut(&str, &[TrainSlice]) -> Result<(), String>,
{
    let base_sha = normalize_oid(&plan.base_sha)?;
    let mut active = plan.ordered_slices.clone();
    let mut dropped = plan.dropped.clone();
    let mut checks_run: u32 = 0;
    let mut bisect_rounds: u32 = 0;
    let mut base_verified = false;

    loop {
        if active.is_empty() {
            return Ok(TrainBuildOutcome {
                base_sha,
                status: TrainBuildStatus::Empty,
                included_slices: Vec::new(),
                dropped_slices: dropped,
                rollup_commit_sha: None,
                rollup_tree_oid: None,
                checks_run,
                bisect_rounds,
            });
        }

        let mat = materialize_rollup(repo_path, &base_sha, &active, git)?;
        dropped.extend(mat.dropped);
        active = mat.included;

        let Some(commit_sha) = mat.commit_sha else {
            return Ok(TrainBuildOutcome {
                base_sha,
                status: TrainBuildStatus::Empty,
                included_slices: Vec::new(),
                dropped_slices: dropped,
                rollup_commit_sha: None,
                rollup_tree_oid: None,
                checks_run,
                bisect_rounds,
            });
        };

        checks_run = checks_run.saturating_add(1);
        match check(&commit_sha, &active) {
            Ok(()) => {
                return Ok(TrainBuildOutcome {
                    base_sha,
                    status: TrainBuildStatus::Passed,
                    included_slices: active,
                    dropped_slices: dropped,
                    rollup_commit_sha: Some(commit_sha),
                    rollup_tree_oid: mat.tree_oid,
                    checks_run,
                    bisect_rounds,
                });
            }
            Err(err) => {
                // Before bisecting, verify `base_sha` itself once so a broken base or
                // environment does not falsely drop every slice as `CheckFailed`.
                if !base_verified {
                    base_verified = true;
                    checks_run = checks_run.saturating_add(1);
                    if check(&base_sha, &[]).is_err() {
                        return Ok(TrainBuildOutcome {
                            base_sha,
                            status: TrainBuildStatus::BaseCheckFailed,
                            included_slices: Vec::new(),
                            dropped_slices: dropped,
                            rollup_commit_sha: None,
                            rollup_tree_oid: None,
                            checks_run,
                            bisect_rounds,
                        });
                    }
                }
                if bisect_rounds >= MAX_BISECT_ROUNDS {
                    for slice in active.drain(..) {
                        dropped.push(DroppedTrainSlice {
                            slice,
                            reason: TrainDropReason::BisectLimitReached,
                        });
                    }
                    return Ok(TrainBuildOutcome {
                        base_sha,
                        status: TrainBuildStatus::Failed,
                        included_slices: Vec::new(),
                        dropped_slices: dropped,
                        rollup_commit_sha: None,
                        rollup_tree_oid: None,
                        checks_run,
                        bisect_rounds,
                    });
                }
                bisect_rounds = bisect_rounds.saturating_add(1);
                let (culprit_idx, detail) = bisect_culprit(
                    repo_path,
                    &base_sha,
                    &active,
                    &err,
                    git,
                    &mut check,
                    &mut checks_run,
                )?;
                let offending = active.remove(culprit_idx);
                dropped.push(DroppedTrainSlice {
                    slice: offending,
                    reason: TrainDropReason::CheckFailed { detail },
                });
            }
        }
    }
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
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap();
        assert_eq!(plan.ordered_slices.len(), 5);

        // Verify by reading the actual virtual rollup commit via `git show` (still non-mutating).
        let repo_path = dir.path().to_path_buf();
        let outcome = build_rollup(&repo_path, &plan, &git, |commit_sha, slices| {
            for s in slices {
                let path = format!("{commit_sha}:slice_{}.txt", s.pr_number);
                let body = run_git(&repo_path, &["show", &path]);
                if body.contains("BROKEN") {
                    return Err(format!("slice_{} failed check", s.pr_number));
                }
            }
            Ok(())
        })
        .unwrap();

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
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap();

        let outcome = build_rollup(dir.path(), &plan, &git, |_commit, slices| {
            if slices.iter().any(|s| s.pr_number == 11) {
                return Err("pr 11 failed".into());
            }
            if slices.iter().any(|s| s.pr_number == 13) {
                return Err("pr 13 failed".into());
            }
            Ok(())
        })
        .unwrap();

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
        .unwrap();

        let outcome = build_rollup(dir.path(), &plan, &git, |_commit, slices| {
            if slices.is_empty() {
                Ok(())
            } else {
                Err("slice fails".into())
            }
        })
        .unwrap();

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
        .unwrap();

        let outcome = build_rollup(dir.path(), &plan, &git, |_commit, _slices| {
            Err("base environment broken".into())
        })
        .unwrap();

        assert_eq!(outcome.status, TrainBuildStatus::BaseCheckFailed);
        assert!(outcome.included_slices.is_empty());
        assert!(outcome.dropped_slices.is_empty());
        assert_eq!(outcome.bisect_rounds, 0);
        assert_eq!(outcome.checks_run, 2);
    }
}
