//! User-defined restrictions layered over existing workspace and indexing permissions.
#![forbid(unsafe_code)]
use serde::{Deserialize, Serialize};

/// Empty lists impose no additional restrictions.
#[derive(Default, Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilePolicy {
    /// Absolute directory allowlist.
    pub allowed_roots: Vec<String>,
    /// Absolute paths or individual directory names.
    pub blocked_paths: Vec<String>,
    /// Single-component wildcard rules.
    pub blocked_globs: Vec<String>,
}

/// Explanation for the Settings path tester.
#[derive(Debug, Serialize)]
pub struct FileAccessDecision {
    /// Whether the policy permits the path.
    pub allowed: bool,
    /// Stable reason code.
    pub reason: &'static str,
    /// Original rule spelling, if matched.
    pub matched_rule: Option<String>,
}
