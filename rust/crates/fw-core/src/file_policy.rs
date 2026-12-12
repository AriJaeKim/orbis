//! User-defined restrictions layered over existing workspace and indexing permissions.
#![forbid(unsafe_code)]
use serde::{Deserialize, Serialize};

/// User-selected visibility layer. Native workspace safety still applies.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Require an explicit allowlist match.
    Specific,
    /// Only apply exclusions.
    #[default]
    Exclusions,
    /// Explicitly bypass saved visibility rules.
    FullAccess,
}

/// An additional component exclusion scoped to a project directory.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectExclusion {
    /// Absolute project directory.
    pub root: String,
    /// Component name or wildcard.
    pub pattern: String,
}

/// Saved visibility policy.
#[derive(Default, Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilePolicy {
    /// Explicit access mode.
    pub mode: Mode,
    /// Optional additional project restrictions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_exclusions: Vec<ProjectExclusion>,
    /// Absolute directory or file allowlist.
    pub allowed_roots: Vec<String>,
    /// Absolute paths or individual directory names.
    pub blocked_paths: Vec<String>,
    /// Single-component wildcard rules.
    pub blocked_globs: Vec<String>,
}

/// Explanation for the Settings path tester.
#[derive(Debug, Serialize)]
pub struct FileAccessDecision {
    /// Active saved mode.
    pub mode: Mode,
    /// Whether the policy permits the path.
    pub allowed: bool,
    /// Stable reason code.
    pub reason: &'static str,
    /// Original rule spelling, if matched.
    pub matched_rule: Option<String>,
}
