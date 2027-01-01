//! Read-only observations from the daemon's installation directory.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BinaryDiagnostics {
    pub schema_version: u8,
    pub binaries: [BinaryDiagnostic; 4],
    /// True only when all four images carry the same known, clean commit.
    pub all_match: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BinaryDiagnostic {
    pub name: String,
    pub path: Option<String>,
    pub exists: Option<bool>,
    pub sha256: Option<String>,
    pub commit_sha: Option<String>,
    pub clean: Option<bool>,
    /// Compiled commit of the running daemon. Null for siblings or unstamped builds.
    pub running_commit_sha: Option<String>,
    /// Whether the daemon path and clean build frame match the running daemon.
    /// Null for siblings or when either identity is unknown.
    pub running_from_path: Option<bool>,
}
