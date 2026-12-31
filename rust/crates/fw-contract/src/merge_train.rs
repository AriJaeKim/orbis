//! Wire and planning contracts for Self-Healing CI repair drafting and
//! Rollup Merge Train planning and building (v0.7.0 F4.3–F4.5).
#![forbid(unsafe_code)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Candidate pull-request slice in a rollup merge train.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrainSlice {
    pub pr_number: u64,
    pub pr_url: String,
    pub head_sha: String,
    #[serde(default)]
    pub title: String,
    /// Lower values are scheduled earlier when conflict counts tie.
    #[serde(default)]
    pub priority: u32,
}

/// Structured reason a candidate slice was dropped from a merge train plan or build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrainDropReason {
    InvalidSlice {
        detail: String,
    },
    BaseConflict {
        detail: String,
    },
    PairwiseConflict {
        conflicts_with_pr: u64,
        detail: String,
    },
    RollupMergeConflict {
        detail: String,
    },
    CheckFailed {
        detail: String,
    },
    BisectLimitReached,
    CapacityExceeded,
}

/// A slice excluded during planning or rollup verification, with its drop reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DroppedTrainSlice {
    pub slice: TrainSlice,
    pub reason: TrainDropReason,
}

/// Recorded pairwise conflict between two candidate slices relative to the train base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairwiseConflict {
    pub pr_a: u64,
    pub pr_b: u64,
    pub detail: String,
}

/// Conflict-free ordered merge train plan produced without mutating any working checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeTrainPlan {
    pub base_sha: String,
    pub ordered_slices: Vec<TrainSlice>,
    #[serde(default)]
    pub dropped: Vec<DroppedTrainSlice>,
    #[serde(default)]
    pub pairwise_conflicts: Vec<PairwiseConflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollup_tree_oid: Option<String>,
}

/// Terminal outcome status of building and verifying a candidate rollup train.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrainBuildStatus {
    Passed,
    Empty,
    BaseCheckFailed,
    Failed,
}

/// Result of building a candidate rollup commit/tree and bisecting any offending slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrainBuildOutcome {
    pub base_sha: String,
    pub status: TrainBuildStatus,
    pub included_slices: Vec<TrainSlice>,
    #[serde(default)]
    pub dropped_slices: Vec<DroppedTrainSlice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollup_commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollup_tree_oid: Option<String>,
    pub checks_run: u32,
    pub bisect_rounds: u32,
}

/// Machine-checkable safety constraints attached to every automated CI repair packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepairSafetyPolicy {
    pub forbid_test_deletion_or_skip: bool,
    pub forbid_workflow_edits: bool,
    pub forbid_file_size_cap_raises: bool,
    pub forbid_merge_commands: bool,
    pub forbidden_path_prefixes: Vec<String>,
}

impl RepairSafetyPolicy {
    /// Strict non-negotiable safety policy for automated CI repair packets.
    pub fn strict_default() -> Self {
        Self {
            forbid_test_deletion_or_skip: true,
            forbid_workflow_edits: true,
            forbid_file_size_cap_raises: true,
            forbid_merge_commands: true,
            forbidden_path_prefixes: vec![
                ".github/workflows/".to_owned(),
                "tools/file_size_baseline.json".to_owned(),
                "tools/file_size_policy.json".to_owned(),
                "tools/file_size_waivers.json".to_owned(),
                "tools/file_size/".to_owned(),
            ],
        }
    }
}

/// Strictly bounded, fixed-vocabulary repair task packet drafted from a CI classification.
/// Never carries raw untrusted CI log prose as executable instructions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepairDraftSpec {
    pub pr_url: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub job_name: String,
    pub failure_class: String,
    pub matched_rule: String,
    pub recommended_action: String,
    pub fixed_summary: String,
    #[serde(default)]
    pub structured_signals: Vec<String>,
    pub attempt_number: u32,
    pub remaining_attempts: u32,
    pub max_attempts: u32,
    pub safety_policy: RepairSafetyPolicy,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_train_plan_and_outcome_roundtrip_json() {
        let slice = TrainSlice {
            pr_number: 42,
            pr_url: "https://github.com/example/orbis/pull/42".into(),
            head_sha: "a".repeat(40),
            title: "feat: clean slice".into(),
            priority: 1,
        };
        let plan = MergeTrainPlan {
            base_sha: "b".repeat(40),
            ordered_slices: vec![slice.clone()],
            dropped: vec![DroppedTrainSlice {
                slice: TrainSlice {
                    pr_number: 43,
                    pr_url: "https://github.com/example/orbis/pull/43".into(),
                    head_sha: "c".repeat(40),
                    title: "feat: conflicting".into(),
                    priority: 2,
                },
                reason: TrainDropReason::PairwiseConflict {
                    conflicts_with_pr: 42,
                    detail: "CONFLICT (content): Merge conflict in src/lib.rs".into(),
                },
            }],
            pairwise_conflicts: vec![PairwiseConflict {
                pr_a: 42,
                pr_b: 43,
                detail: "CONFLICT (content): Merge conflict in src/lib.rs".into(),
            }],
            rollup_tree_oid: Some("d".repeat(40)),
        };
        let encoded = serde_json::to_string(&plan).unwrap();
        let decoded: MergeTrainPlan = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, plan);

        let outcome = TrainBuildOutcome {
            base_sha: "b".repeat(40),
            status: TrainBuildStatus::Passed,
            included_slices: vec![slice],
            dropped_slices: vec![],
            rollup_commit_sha: Some("e".repeat(40)),
            rollup_tree_oid: Some("d".repeat(40)),
            checks_run: 1,
            bisect_rounds: 0,
        };
        let encoded = serde_json::to_string(&outcome).unwrap();
        let decoded: TrainBuildOutcome = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, outcome);
    }

    #[test]
    fn repair_draft_spec_roundtrip_json() {
        let spec = RepairDraftSpec {
            pr_url: "https://github.com/example/orbis/pull/99".into(),
            pr_number: 99,
            head_sha: "1".repeat(40),
            job_name: "rust-clippy".into(),
            failure_class: "lint_or_clippy".into(),
            matched_rule: "lint_clippy_error".into(),
            recommended_action: "repair_attempt".into(),
            fixed_summary: "Rust clippy reported an error diagnostic.".into(),
            structured_signals: vec!["error: clippy::needless_return".into()],
            attempt_number: 1,
            remaining_attempts: 1,
            max_attempts: 2,
            safety_policy: RepairSafetyPolicy::strict_default(),
        };
        let encoded = serde_json::to_string(&spec).unwrap();
        let decoded: RepairDraftSpec = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, spec);
        assert!(decoded.safety_policy.forbid_test_deletion_or_skip);
        assert!(decoded.safety_policy.forbid_workflow_edits);
        assert!(decoded.safety_policy.forbid_file_size_cap_raises);
        assert!(decoded.safety_policy.forbid_merge_commands);
    }
}
