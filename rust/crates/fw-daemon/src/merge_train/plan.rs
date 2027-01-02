//! Conflict-free Rollup Merge Train planner using non-mutating `git merge-tree --write-tree`.
#![forbid(unsafe_code)]

use super::{
    GitMergeTreeOps, MAX_TRAIN_SLICES, MergeTrainError, MergeTreeOutcome, RegenerationStep,
    TouchedPath,
    generated::regeneration_steps,
    mwis::{self, MwisNode},
    normalize_oid,
    probe::{needs_probe, par_map},
};
use fw_contract::merge_train::{
    DroppedTrainSlice, MergeTrainPlan, PairwiseConflict, TrainDropReason, TrainSlice,
};
use serde::Serialize;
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

/// A plan plus what the merge probes learned while making it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrainPlanReport {
    pub plan: MergeTrainPlan,
    /// Unquoted paths from base, pair and cumulative three-way conflicts.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub conflicting_paths: BTreeSet<String>,
    /// Generators to run once over the finished rollup, because kept slices collide only in
    /// files those generators write.
    pub regenerate: Vec<RegenerationStep>,
    pub pair_probes_run: usize,
    /// Pairs whose changed paths cannot collide, so no merge probe was spent on them.
    pub pair_probes_skipped: usize,
}

/// Keep valid, distinct slices up to the train capacity with normalized SHAs. The rest go to
/// `dropped` with a reason.
pub(super) fn admit_slices(
    candidates: &[TrainSlice],
    dropped: &mut Vec<DroppedTrainSlice>,
) -> Vec<TrainSlice> {
    let mut admitted = Vec::new();
    let mut seen_prs = BTreeSet::new();
    for slice in candidates {
        let invalid = |detail: &str| TrainDropReason::InvalidSlice { detail: detail.to_owned() };
        let verdict = if admitted.len() >= MAX_TRAIN_SLICES {
            Err(TrainDropReason::CapacityExceeded)
        } else {
            validate_slice(slice).map_err(invalid).and_then(|sha| {
                if seen_prs.insert(slice.pr_number) {
                    Ok(sha)
                } else {
                    Err(invalid("duplicate_pr_number"))
                }
            })
        };
        match verdict {
            Ok(head_sha) => admitted.push(TrainSlice { head_sha, ..slice.clone() }),
            Err(reason) => dropped.push(DroppedTrainSlice { slice: slice.clone(), reason }),
        }
    }
    admitted
}

/// A slice merged alone onto the train base.
struct BaseMerged {
    slice: TrainSlice,
    commit: String,
    touched: Option<Vec<TouchedPath>>,
}

/// Plan a conflict-free ordered merge train against `base_sha` without mutating any
/// working checkout, index, or branch ref.
pub fn plan_train(
    repo_path: &Path,
    base_sha: &str,
    candidates: &[TrainSlice],
    git: &dyn GitMergeTreeOps,
) -> Result<TrainPlanReport, MergeTrainError> {
    let base_sha = normalize_oid(base_sha)?;
    let mut dropped = Vec::new();
    let valid_slices = admit_slices(candidates, &mut dropped);

    // Phase 1: Merge each candidate against `base_sha` into a virtual base-merged commit so
    // Phase 2 compares only each PR's delta on top of `base_sha` (preventing false conflicts
    // for branches behind `base_sha`).
    let merged = par_map(&valid_slices, |slice| {
        let tree_oid = match git.merge_tree(repo_path, &base_sha, &slice.head_sha, None)? {
            MergeTreeOutcome::Clean { tree_oid }
            | MergeTreeOutcome::GeneratedOnly { tree_oid, .. } => tree_oid,
            MergeTreeOutcome::Conflict { detail, paths } => {
                let reason = TrainDropReason::BaseConflict { detail };
                return Ok(Err((DroppedTrainSlice { slice: slice.clone(), reason }, paths)));
            }
        };
        let msg = format!("rollup plan base-merge #{}", slice.pr_number);
        let commit =
            git.commit_tree(repo_path, &tree_oid, &[&base_sha, &slice.head_sha], &msg)?;
        let touched = git.touched_paths(repo_path, &base_sha, &commit)?;
        Ok(Ok(BaseMerged { slice: slice.clone(), commit, touched }))
    })?;
    let mut base_clean: Vec<BaseMerged> = Vec::new();
    let mut conflicting_paths = BTreeSet::new();
    for result in merged {
        match result {
            Ok(merged) => base_clean.push(merged),
            Err((drop, paths)) => {
                conflicting_paths.extend(paths);
                dropped.push(drop);
            }
        }
    }

    // Phase 2: Pairwise non-mutating `merge-tree --write-tree` probes using the Phase-1
    // base-merged virtual commits, only for pairs whose changed paths could collide. Passing
    // `None` lets Git use real commit ancestry so stacked PRs merge cleanly without false
    // conflicts, while behind-base PRs are already normalized onto `base_sha` by Phase 1.
    let all_pairs = || {
        base_clean.iter().enumerate().flat_map(|(i, a)| base_clean[i + 1..].iter().map(move |b| (a, b)))
    };
    let pairs: Vec<(&BaseMerged, &BaseMerged)> = all_pairs()
        .filter(|(a, b)| needs_probe(a.touched.as_deref(), b.touched.as_deref()))
        .collect();
    let pair_probes_run = pairs.len();
    let pair_probes_skipped = all_pairs().count() - pair_probes_run;
    let probes = par_map(&pairs, |(a, b)| git.merge_tree(repo_path, &a.commit, &b.commit, None))?;

    let mut pairwise_conflicts = Vec::new();
    let mut conflict_map: BTreeMap<u64, BTreeMap<u64, String>> = BTreeMap::new();
    for ((a, b), outcome) in pairs.into_iter().zip(probes) {
        let MergeTreeOutcome::Conflict { detail, paths } = outcome else {
            continue;
        };
        conflicting_paths.extend(paths);
        let (a, b) = (a.slice.pr_number, b.slice.pr_number);
        conflict_map.entry(a).or_default().insert(b, detail.clone());
        conflict_map.entry(b).or_default().insert(a, detail.clone());
        pairwise_conflicts.push(PairwiseConflict { pr_a: a.min(b), pr_b: a.max(b), detail });
    }

    // Phase 3: Solve exact Maximum Weight Independent Set (MWIS) over the conflict graph
    // (generated-artifact collisions were already quotiented out of `pairwise_conflicts`).
    let mwis_nodes: Vec<MwisNode> = base_clean
        .iter()
        .map(|BaseMerged { slice: s, .. }| MwisNode {
            key: s.pr_number,
            weight: mwis::slice_weight(s.priority),
        })
        .collect();
    let index_by_pr: BTreeMap<u64, usize> = base_clean
        .iter()
        .enumerate()
        .map(|(idx, BaseMerged { slice: s, .. })| (s.pr_number, idx))
        .collect();
    let conflict_edges: Vec<(usize, usize)> = pairwise_conflicts
        .iter()
        .filter_map(|c| Some((*index_by_pr.get(&c.pr_a)?, *index_by_pr.get(&c.pr_b)?)))
        .collect();
    let selected_set: BTreeSet<usize> =
        mwis::solve(&mwis_nodes, &conflict_edges).selected.into_iter().collect();

    // Deterministic ordering within selected and excluded sets: fewer conflicts first so
    // clean PRs land ahead of contentious ones, then priority ASC, then pr_number ASC.
    let order_key = |entry: &BaseMerged| {
        let s = &entry.slice;
        let degree = conflict_map.get(&s.pr_number).map_or(0, BTreeMap::len);
        (degree, s.priority, s.pr_number)
    };
    let mut selected_slices: Vec<BaseMerged> = Vec::with_capacity(selected_set.len());
    let mut excluded_slices: Vec<BaseMerged> =
        Vec::with_capacity(base_clean.len().saturating_sub(selected_set.len()));
    for (idx, entry) in base_clean.into_iter().enumerate() {
        if selected_set.contains(&idx) {
            selected_slices.push(entry);
        } else {
            excluded_slices.push(entry);
        }
    }
    selected_slices.sort_by_key(order_key);
    excluded_slices.sort_by_key(order_key);
    selected_slices.extend(excluded_slices);

    // Phase 4: Cumulative merge-tree verification on the MWIS-selected subset first; any
    // excluded slice whose conflict partner was dropped by a cumulative 3-way conflict is
    // re-checked naturally instead of citing a missing blocker.
    let mut ordered_slices: Vec<TrainSlice> = Vec::new();
    let mut current_commit = base_sha.clone();
    let mut rollup_tree_oid: Option<String> = None;
    let mut stale_generated: BTreeSet<String> = BTreeSet::new();

    for BaseMerged { slice, .. } in selected_slices {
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

        let tree_oid = match git.merge_tree(repo_path, &current_commit, &slice.head_sha, None)? {
            MergeTreeOutcome::Clean { tree_oid } => tree_oid,
            MergeTreeOutcome::GeneratedOnly { tree_oid, generated_paths } => {
                stale_generated.extend(generated_paths);
                tree_oid
            }
            MergeTreeOutcome::Conflict { detail, paths } => {
                conflicting_paths.extend(paths);
                let reason = TrainDropReason::RollupMergeConflict { detail };
                dropped.push(DroppedTrainSlice { slice, reason });
                continue;
            }
        };
        let msg = format!("rollup plan slice #{}", slice.pr_number);
        current_commit =
            git.commit_tree(repo_path, &tree_oid, &[&current_commit, &slice.head_sha], &msg)?;
        rollup_tree_oid = Some(tree_oid);
        ordered_slices.push(slice);
    }

    Ok(TrainPlanReport {
        plan: MergeTrainPlan {
            base_sha,
            ordered_slices,
            dropped,
            pairwise_conflicts,
            rollup_tree_oid,
        },
        conflicting_paths,
        regenerate: regeneration_steps(&stale_generated),
        pair_probes_run,
        pair_probes_skipped,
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
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap().plan;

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
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap().plan;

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
        let plan = plan_train(dir.path(), &new_base, &candidates, &git).unwrap().plan;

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
        let plan = plan_train(dir.path(), &new_base, &candidates, &git).unwrap().plan;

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
        let plan = plan_train(dir.path(), &base_sha, &candidates, &git).unwrap().plan;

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
