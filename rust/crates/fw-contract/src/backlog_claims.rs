//! Task leases. One Main computer grants every lease from its backlog ledger.
use crate::work::BacklogItem;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const DEFAULT_LEASE_TTL_S: i64 = 900;
pub const MIN_LEASE_TTL_S: i64 = 30;
pub const MAX_LEASE_TTL_S: i64 = 86_400;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaimBacklogRequest {
    /// Name of the computer doing the work. Default: this computer. Main uses the linked name for a peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    pub worker_id: String,
    /// 30 to 86400 seconds. Default 900.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 30, max = 86400))]
    pub lease_ttl_s: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaimNextBacklogRequest {
    /// Repository of the task, as stored in the item's `repo` field.
    #[serde(default, alias = "repo", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_id: Option<String>,
    /// Default: this computer. Main uses the linked name for a peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    pub worker_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 30, max = 86400))]
    pub lease_ttl_s: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatBacklogRequest {
    pub lease_id: String,
    /// The lease lasts at least this long from now. It is never shortened. Default 900.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 30, max = 86400))]
    pub extend_ttl_s: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseBacklogRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Operator override on Main. Linked peers cannot use it.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompleteBacklogRequest {
    pub lease_id: String,
    /// HTTPS address of the pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SliceChild {
    pub title: String,
    /// Default: the parent's priority, or P2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Repository-relative paths. Tasks with overlapping paths are never leased together.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_scope: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// With `parent_id`, a repeat returns `already_split` while a child is unfinished. Without it, a
/// repeat adds the tasks again, so look for them on Main before you retry a request that got no reply.
pub struct SplitSliceRequest {
    /// Required without `parent_id`.
    #[serde(default, alias = "repo", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Open, unclaimed item to split. It must not be a child of another item, and it can have at
    /// most 50 children in total. It can be claimed again after its children finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Required without `parent_id`. Default: the parent's slice, or its ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_id: Option<String>,
    #[schemars(length(min = 1, max = 50))]
    pub children: Vec<SliceChild>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BacklogLeaseResponse {
    pub ok: bool,
    pub item: BacklogItem,
    /// Secret of the claim holder. Other responses never include it.
    pub lease_id: String,
    pub claimed_by_host: String,
    pub worker_id: String,
    pub expires_at: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BacklogHeartbeatResponse {
    pub ok: bool,
    pub id: String,
    pub expires_at: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BacklogLeaseEnded {
    pub ok: bool,
    pub item: BacklogItem,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SplitSliceResponse {
    pub ok: bool,
    pub slice_id: String,
    pub parent_id: Option<String>,
    pub items: Vec<BacklogItem>,
}

/// Body of a `409 Conflict`. `already_claimed` and `file_scope_conflict` name the holder.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BacklogLeaseConflict {
    /// `already_claimed`, `file_scope_conflict`, `not_claimable`, `not_claimed`,
    /// `lease_expired`, `lease_mismatch`, `already_terminal`, `already_split`,
    /// `split_too_deep` or `too_many_children`.
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}
