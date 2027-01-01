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
    /// Whether this path is the running executable, when directly observable.
    pub running_from_path: Option<bool>,
}
