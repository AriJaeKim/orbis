//! Conflict-free Rollup Merge Train planner using non-mutating `git merge-tree --write-tree`.
#![forbid(unsafe_code)]

use super::{
    GitMergeTreeOps, MAX_TRAIN_SLICES, MergeTrainError, MergeTreeOutcome, normalize_oid,
};
use fw_contract::merge_train::{
    DroppedTrainSlice, MergeTrainPlan, PairwiseConflict, TrainDropReason, TrainSlice,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

fn validate_slice(slice: &TrainSlice) -> Result<String, &'static str> {
    if slice.pr_number == 0 {
        return Err("invalid_pr_number");
    }
    if slice.pr_url.trim().is_empty() || slice.pr_url.chars().any(char::is_control) {
        return Err("invalid_pr_url");
    }
    normalize_oid(&slice.head_sha).map_err(|_| "invalid_head_sha")
}

/// Plan a conflict-free ordered merge train against `base_sha` without mutating any
/// working checkout, index, or branch ref.
pub fn plan_train(
    repo_path: &Path,
    base_sha: &str,
    candidates: &[TrainSlice],
    git: &dyn GitMergeTreeOps,
) -> Result<MergeTrainPlan, MergeTrainError> {
    let base_sha = normalize_oid(base_sha)?;
    let mut dropped = Vec::new();
    let mut valid_slices = Vec::new();
    let mut seen_prs = BTreeSet::new();

    for slice in candidates {
        if valid_slices.len() >= MAX_TRAIN_SLICES {
            dropped.push(DroppedTrainSlice {
                slice: slice.clone(),
                reason: TrainDropReason::CapacityExceeded,
            });
            continue;
        }
        let normalized_sha = match validate_slice(slice) {
            Ok(sha) => sha,
            Err(detail) => {
                dropped.push(DroppedTrainSlice {
                    slice: slice.clone(),
                    reason: TrainDropReason::InvalidSlice {
                        detail: detail.to_owned(),
                    },
                });
                continue;
            }
        };
        if !seen_prs.insert(slice.pr_number) {
            dropped.push(DroppedTrainSlice {
                slice: slice.clone(),
                reason: TrainDropReason::InvalidSlice {
                    detail: "duplicate_pr_number".to_owned(),
                },
            });
            continue;
        }
        let mut normalized = slice.clone();
        normalized.head_sha = normalized_sha;
        valid_slices.push(normalized);
    }

    // Phase 1: Merge each candidate against `base_sha` into a virtual base-merged commit so
    // Phase 2 compares only each PR's delta on top of `base_sha` (preventing false conflicts
    // for branches behind `base_sha`).
    let mut base_clean: Vec<(TrainSlice, String)> = Vec::new();
    for slice in valid_slices {
        match git.merge_tree(repo_path, &base_sha, &slice.head_sha, None)? {
            MergeTreeOutcome::Clean { tree_oid } => {
                let msg = format!("rollup plan base-merge #{}", slice.pr_number);
                let rebased = git.commit_tree(
                    repo_path,
                    &tree_oid,
                    &[&base_sha, &slice.head_sha],
                    &msg,
                )?;
                base_clean.push((slice, rebased));
            }
            MergeTreeOutcome::Conflict { detail } => {
                dropped.push(DroppedTrainSlice {
                    slice,
                    reason: TrainDropReason::BaseConflict { detail },
                });
            }
        }
    }

    // Phase 2: Pairwise non-mutating `merge-tree --write-tree` probes using the Phase-1
    // base-merged virtual commits. Passing `None` lets Git use real commit ancestry so
    // stacked PRs merge cleanly without false conflicts, while behind-base PRs are already
    // normalized onto `base_sha` by Phase 1.
    let mut pairwise_conflicts = Vec::new();
    let mut conflict_map: BTreeMap<u64, BTreeMap<u64, String>> = BTreeMap::new();
    for i in 0..base_clean.len() {
        for j in (i + 1)..base_clean.len() {
            let (a, a_merged) = &base_clean[i];
            let (b, b_merged) = &base_clean[j];
            if let MergeTreeOutcome::Conflict { detail } =
                git.merge_tree(repo_path, a_merged, b_merged, None)?
            {
                let (pr_a, pr_b) = if a.pr_number <= b.pr_number {
                    (a.pr_number, b.pr_number)
                } else {
                    (b.pr_number, a.pr_number)
                };
                pairwise_conflicts.push(PairwiseConflict {
                    pr_a,
                    pr_b,
                    detail: detail.clone(),
                });
                conflict_map
                    .entry(a.pr_number)
                    .or_default()
                    .insert(b.pr_number, detail.clone());
                conflict_map
                    .entry(b.pr_number)
                    .or_default()
                    .insert(a.pr_number, detail);
            }
        }
    }

    // Phase 3: Deterministic ordering — prefer fewer conflicts first so one noisy PR does
    // not displace multiple clean PRs, then by priority ASC, then pr_number ASC.
    base_clean.sort_by_key(|(s, _)| {
        let degree = conflict_map.get(&s.pr_number).map_or(0, BTreeMap::len);
        (degree, s.priority, s.pr_number)
    });

    // Phase 4: Greedy conflict-free assembly with cumulative merge-tree verification.
    let mut ordered_slices: Vec<TrainSlice> = Vec::new();
    let mut current_commit = base_sha.clone();
    let mut rollup_tree_oid: Option<String> = None;

    for (slice, _) in base_clean {
        if let Some((&blocking_pr, detail)) = conflict_map
            .get(&slice.pr_number)
            .and_then(|neighbors| {
                ordered_slices
                    .iter()
                    .find_map(|accepted| {
                        neighbors
                            .get(&accepted.pr_number)
                            .map(|d| (&accepted.pr_number, d))
                    })
            })
        {
            dropped.push(DroppedTrainSlice {
                slice,
                reason: TrainDropReason::PairwiseConflict {
                    conflicts_with_pr: blocking_pr,
                    detail: detail.clone(),
                },
            });
            continue;
        }

        match git.merge_tree(repo_path, &current_commit, &slice.head_sha, None)? {
            MergeTreeOutcome::Clean { tree_oid } => {
                let msg = format!("rollup plan slice #{}", slice.pr_number);
                let next_commit = git.commit_tree(
                    repo_path,
                    &tree_oid,
                    &[&current_commit, &slice.head_sha],
                    &msg,
                )?;
                current_commit = next_commit;
                rollup_tree_oid = Some(tree_oid);
                ordered_slices.push(slice);
            }
            MergeTreeOutcome::Conflict { detail } => {
                dropped.push(DroppedTrainSlice {
                    slice,
                    reason: TrainDropReason::RollupMergeConflict { detail },
                });
            }
        }
    }

    Ok(MergeTrainPlan {
        base_sha,
        ordered_slices,
        dropped,
        pairwise_conflicts,
        rollup_tree_oid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge_train::{
        SystemGitMergeTree,
        test_repo::{TempDir, commit_branch_change, init_base_repo, run_git},
    };

    fn make_slice(pr_number: u64, head_sha: String, priority: u32) -> TrainSlice {
        TrainSlice {
            pr_number,
            pr_url: format!("https://github.com/example/orbis/pull/{pr_number}"),
            head_sha,
            title: format!("PR #{pr_number}"),
            priority,
        }
    }

    #[test]
    fn plans_clean_non_conflicting_slices_without_mutating_checkout() {
        let dir = TempDir::new().unwrap();
        let base_sha = init_base_repo(dir.path());
        let sha1 = commit_branch_change(dir.path(), &base_sha, "pr-1", "a.txt", "alpha\n");
        let sha2 = commit_branch_change(dir.path(), &base_sha, "pr-2", "b.txt", "beta\n");
        let sha3 = commit_branch_change(dir.path(), &base_sha, "pr-3", "c.txt", "gamma\n");

        let candidates = vec![
            make_slice(103, sha3, 2),
            make_slice(101, sha1, 0),
            make_slice(102, sha2, 1),
        ];
        let git = SystemGitMergeTree::default();
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap();

        assert_eq!(plan.base_sha, base_sha);
        let ordered_prs: Vec<u64> = plan.ordered_slices.iter().map(|s| s.pr_number).collect();
        assert_eq!(ordered_prs, vec![101, 102, 103]);
        assert!(plan.dropped.is_empty());
        assert!(plan.pairwise_conflicts.is_empty());
        assert!(plan.rollup_tree_oid.is_some());

        // Working checkout and HEAD must be completely untouched.
        assert_eq!(run_git(dir.path(), &["rev-parse", "HEAD"]), base_sha);
        assert!(run_git(dir.path(), &["status", "--porcelain"]).is_empty());
    }

    #[test]
    fn detects_pairwise_conflict_and_keeps_conflict_free_subset() {
        let dir = TempDir::new().unwrap();
        let base_sha = init_base_repo(dir.path());
        // PR 10 and PR 11 both edit shared.txt on line 1 -> conflict.
        let sha10 = commit_branch_change(
            dir.path(),
            &base_sha,
            "pr-10",
            "shared.txt",
            "pr10-line1\nline2\nline3\n",
        );
        let sha11 = commit_branch_change(
            dir.path(),
            &base_sha,
            "pr-11",
            "shared.txt",
            "pr11-line1\nline2\nline3\n",
        );
        // PR 12 edits an independent file -> clean with both.
        let sha12 = commit_branch_change(dir.path(), &base_sha, "pr-12", "extra.txt", "ok\n");

        let candidates = vec![
            make_slice(10, sha10, 1),
            make_slice(11, sha11, 2),
            make_slice(12, sha12, 3),
        ];
        let git = SystemGitMergeTree::default();
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap();

        assert_eq!(plan.pairwise_conflicts.len(), 1);
        assert_eq!(plan.pairwise_conflicts[0].pr_a, 10);
        assert_eq!(plan.pairwise_conflicts[0].pr_b, 11);

        let ordered_prs: Vec<u64> = plan.ordered_slices.iter().map(|s| s.pr_number).collect();
        // PR 12 has 0 conflicts so it goes first, then PR 10 (higher priority than 11).
        assert_eq!(ordered_prs, vec![12, 10]);
        assert_eq!(plan.dropped.len(), 1);
        assert_eq!(plan.dropped[0].slice.pr_number, 11);
        assert!(matches!(
            plan.dropped[0].reason,
            TrainDropReason::PairwiseConflict {
                conflicts_with_pr: 10,
                ..
            }
        ));
        assert_eq!(run_git(dir.path(), &["rev-parse", "HEAD"]), base_sha);
    }

    #[test]
    fn drops_base_conflict_and_invalid_slices() {
        let dir = TempDir::new().unwrap();
        let old_base = init_base_repo(dir.path());
        // Advance dev on shared.txt so a stale PR conflicts with the new base.
        let pr_stale = commit_branch_change(
            dir.path(),
            &old_base,
            "pr-stale",
            "shared.txt",
            "stale-change\nline2\nline3\n",
        );
        std::fs::write(dir.path().join("shared.txt"), "new-dev-line1\nline2\nline3\n").unwrap();
        run_git(dir.path(), &["add", "shared.txt"]);
        run_git(dir.path(), &["commit", "-m", "advance dev"]);
        let new_base = run_git(dir.path(), &["rev-parse", "HEAD"]);
        let pr_clean = commit_branch_change(dir.path(), &new_base, "pr-clean", "ok.txt", "ok\n");

        let candidates = vec![
            make_slice(20, pr_stale, 0),
            make_slice(21, pr_clean, 1),
            make_slice(22, "not-a-sha".into(), 2),
        ];
        let git = SystemGitMergeTree::default();
        let plan = plan_train(dir.path(), &new_base, &candidates, &git).unwrap();

        let ordered_prs: Vec<u64> = plan.ordered_slices.iter().map(|s| s.pr_number).collect();
        assert_eq!(ordered_prs, vec![21]);
        assert_eq!(plan.dropped.len(), 2);
        assert!(
            plan.dropped
                .iter()
                .any(|d| d.slice.pr_number == 20 && matches!(d.reason, TrainDropReason::BaseConflict { .. }))
        );
        assert!(
            plan.dropped
                .iter()
                .any(|d| d.slice.pr_number == 22 && matches!(d.reason, TrainDropReason::InvalidSlice { .. }))
        );
    }

    #[test]
    fn behind_base_branch_does_not_falsely_conflict_with_pr_editing_dev_line() {
        let dir = TempDir::new().unwrap();
        let old_base = init_base_repo(dir.path());
        // PR S branches from old_base (behind dev) and touches an independent file.
        let pr_s = commit_branch_change(dir.path(), &old_base, "pr-s", "independent.txt", "ok\n");
        // dev advances and edits shared.txt line 1.
        std::fs::write(dir.path().join("shared.txt"), "dev-line1\nline2\nline3\n").unwrap();
        run_git(dir.path(), &["add", "shared.txt"]);
        run_git(dir.path(), &["commit", "-m", "dev edits shared.txt"]);
        let new_base = run_git(dir.path(), &["rev-parse", "HEAD"]);
        // PR A branches from new_base and edits the dev-touched line in shared.txt.
        let pr_a = commit_branch_change(
            dir.path(),
            &new_base,
            "pr-a",
            "shared.txt",
            "pr-a-line1\nline2\nline3\n",
        );

        let candidates = vec![make_slice(30, pr_s, 0), make_slice(31, pr_a, 1)];
        let git = SystemGitMergeTree::default();
        let plan = plan_train(dir.path(), &new_base, &candidates, &git).unwrap();

        assert!(plan.pairwise_conflicts.is_empty());
        assert!(plan.dropped.is_empty());
        let ordered_prs: Vec<u64> = plan.ordered_slices.iter().map(|s| s.pr_number).collect();
        assert_eq!(ordered_prs, vec![30, 31]);
    }

    #[test]
    fn stacked_prs_editing_same_line_stay_in_train_without_false_conflict() {
        let dir = TempDir::new().unwrap();
        let base_sha = init_base_repo(dir.path());
        // PR A edits shared.txt line 1 on top of base_sha.
        let pr_a = commit_branch_change(
            dir.path(),
            &base_sha,
            "pr-a",
            "shared.txt",
            "pr-a-line1\nline2\nline3\n",
        );
        // PR C is stacked on top of PR A and further edits shared.txt line 1.
        let pr_c = commit_branch_change(
            dir.path(),
            &pr_a,
            "pr-c",
            "shared.txt",
            "pr-c-line1\nline2\nline3\n",
        );

        let candidates = vec![make_slice(40, pr_a, 0), make_slice(41, pr_c, 1)];
        let git = SystemGitMergeTree::default();
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap();

        assert!(plan.pairwise_conflicts.is_empty());
        assert!(plan.dropped.is_empty());
        let ordered_prs: Vec<u64> = plan.ordered_slices.iter().map(|s| s.pr_number).collect();
        assert_eq!(ordered_prs, vec![40, 41]);
        assert!(plan.rollup_tree_oid.is_some());
    }

    #[test]
    fn missing_object_returns_error_instead_of_base_conflict() {
        let dir = TempDir::new().unwrap();
        let base_sha = init_base_repo(dir.path());
        let nonexistent = "f".repeat(40);
        let git = SystemGitMergeTree::default();
        let err = plan_train(dir.path(), &base_sha, &[make_slice(99, nonexistent, 0)], &git)
            .unwrap_err();
        assert!(
            matches!(err, MergeTrainError::MissingObject(_)),
            "expected MissingObject error, got: {err:?}"
        );
    }
}
