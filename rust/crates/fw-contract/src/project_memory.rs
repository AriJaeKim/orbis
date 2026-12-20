//! Wire types for authenticated project memory operations.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, JsonSchema)]
pub struct ProjectMemory {
    pub id: String,
    pub project_id: String,
    pub key: String,
    pub category: String,
    pub content: String,
    pub evidence_ref: Option<String>,
    pub commit_sha: Option<String>,
    pub pinned: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateProjectMemory {
    pub key: String,
    pub category: String,
    pub content: String,
    pub evidence_ref: Option<String>,
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Default, Deserialize, JsonSchema, PartialEq)]
#[serde(deny_unknown_fields)]
#[schemars(extend("minProperties" = 1))]
pub struct PatchProjectMemory {
    /// Compare against the last read revision when supplied by the client.
    #[serde(default, deserialize_with = "super::present")]
    #[schemars(with = "i64")]
    pub expected_updated_at_ms: Option<i64>,
    #[serde(default, deserialize_with = "super::present")]
    #[schemars(with = "String")]
    pub key: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    #[schemars(with = "String")]
    pub category: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    #[schemars(with = "String")]
    pub content: Option<String>,
    #[serde(default, deserialize_with = "super::present")]
    pub evidence_ref: Option<Option<String>>,
    #[serde(default, deserialize_with = "super::present")]
    pub commit_sha: Option<Option<String>>,
    #[serde(default, deserialize_with = "super::present")]
    #[schemars(with = "bool")]
    pub pinned: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
pub struct ProjectMemoryList {
    pub memories: Vec<ProjectMemory>,
}

#[derive(Serialize, JsonSchema)]
pub struct ProjectMemoryResponse {
    pub memory: ProjectMemory,
}

#[derive(Serialize, JsonSchema)]
pub struct ProjectMemoryDeleted {
    pub ok: bool,
}
