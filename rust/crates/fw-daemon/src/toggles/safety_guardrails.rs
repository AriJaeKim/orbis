//! Safety switches are opt-out, including when a saved file predates an individual switch.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyGuardrailsConfig {
    pub protected_path_overlay_and_diff_gate: bool,
    pub signed_junit_merge_receipts: bool,
    pub claude_ml_context_isolation: bool,
    pub commit_reveal_blind_review_receipts: bool,
    pub mutation_and_drift_canaries: bool,
}

impl Default for SafetyGuardrailsConfig {
    fn default() -> Self {
        Self {
            protected_path_overlay_and_diff_gate: true,
            signed_junit_merge_receipts: true,
            claude_ml_context_isolation: true,
            commit_reveal_blind_review_receipts: true,
            mutation_and_drift_canaries: true,
        }
    }
}

pub use fw_contract::settings::SafetyGuardrailsPatch;

impl SafetyGuardrailsConfig {
    pub(super) fn apply(&mut self, patch: &SafetyGuardrailsPatch) {
        if let Some(value) = patch.protected_path_overlay_and_diff_gate {
            self.protected_path_overlay_and_diff_gate = value;
        }
        if let Some(value) = patch.signed_junit_merge_receipts {
            self.signed_junit_merge_receipts = value;
        }
        if let Some(value) = patch.claude_ml_context_isolation {
            self.claude_ml_context_isolation = value;
        }
        if let Some(value) = patch.commit_reveal_blind_review_receipts {
            self.commit_reveal_blind_review_receipts = value;
        }
        if let Some(value) = patch.mutation_and_drift_canaries {
            self.mutation_and_drift_canaries = value;
        }
    }
}
