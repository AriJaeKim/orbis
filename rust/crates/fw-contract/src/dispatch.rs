//! Dispatch fields shared by task evaluation and delegate submission.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Task categories accepted by `POST /v1/dispatch/evaluate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DispatchTaskKind {
    Review,
    BlindReview,
    Implementation,
    Fix,
    Mechanical,
    Research,
    Verification,
}

impl DispatchTaskKind {
    pub const fn requires_worktree(self, text_only: bool) -> bool {
        !text_only && matches!(self, Self::Implementation | Self::Fix)
    }

    /// Returns `true` for review/verification tasks that may draw from the 85%-99%
    /// session review reserve.
    #[must_use]
    pub const fn is_review_class(self) -> bool {
        matches!(self, Self::Review | Self::BlindReview | Self::Verification)
    }
}

/// Risk level of the requested task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

/// Scope size of the requested task (defaults to `medium`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeSize {
    Small,
    #[default]
    Medium,
    Large,
}

/// Provider spellings accepted on blind review requests, including CLI aliases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthorProvider {
    Claude,
    Codex,
    Antigravity,
    Gemini,
    Agy,
    Bonsai,
    Qwen4,
}
