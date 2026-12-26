use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    JsonSchema,
    Serialize,
    Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    ReadOnly,
    #[default]
    Supervised,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}
/// Execution permission boundary for a delegated agent run.
///
/// Ordered strictly from least to most permissive:
/// `ReadOnly < Supervised < AutoAcceptEdits < Auto < FullAccess`.
/// Defaults to [`PermissionMode::Supervised`] (fail-closed, least privilege).
impl PermissionMode {
    /// All permission modes ordered from least to most permissive.
    pub const ALL: [Self; 5] = [
        Self::ReadOnly,
        Self::Supervised,
        Self::AutoAcceptEdits,
        Self::Auto,
        Self::FullAccess,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Supervised => "supervised",
            Self::AutoAcceptEdits => "auto_accept_edits",
            Self::Auto => "auto",
            Self::FullAccess => "full_access",
        }
    }

    /// Returns `true` if `self` grants broader permissions than `parent`.
    pub fn exceeds(self, parent: PermissionMode) -> bool {
        self > parent
    }
}
impl fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
