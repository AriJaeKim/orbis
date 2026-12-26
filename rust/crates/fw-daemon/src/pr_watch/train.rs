//! Merge-train planning and rollup builds for the PR watcher. Nothing here merges a PR.
#![forbid(unsafe_code)]

use super::{PrWatchError, PrWatcher};
use crate::merge_train::{
    self, CheckFailure, MergeTrainError, SystemGitMergeTree, TrainBuildReport, TrainPlanReport,
};
use fw_contract::merge_train::{MergeTrainPlan, TrainSlice};
use std::path::Path;

impl PrWatcher {
    /// Plan a conflict-free ordered rollup merge train against `base_sha` without mutating
    /// any working checkout.
    pub fn plan_merge_train(
        &self,
        repo_path: &Path,
        base_sha: &str,
        candidates: &[TrainSlice],
    ) -> Result<TrainPlanReport, PrWatchError> {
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
    ) -> Result<TrainBuildReport, PrWatchError>
    where
        F: Fn(&str, &[TrainSlice]) -> Result<(), CheckFailure> + Sync,
    {
        let git = SystemGitMergeTree::default();
        merge_train::build_rollup(repo_path, plan, &git, check).map_err(map_train_err)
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
