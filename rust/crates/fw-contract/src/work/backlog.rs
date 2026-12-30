#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BacklogProposal {
    pub title: String,
    pub description: Option<String>,
    pub priority: Option<String>,
    pub project: Option<String>,
    pub source: String,
    pub dedupe_key: Option<String>,
    #[serde(default)]
    pub file_scope: Vec<String>,
    pub tags: Option<Vec<String>>,
    pub routine: Option<bool>,
}

#[derive(Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BacklogPromotion {
    pub priority: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BacklogDismissal {
    pub reason: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct BacklogProposalResponse {
    pub ok: bool,
    pub deduped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_status: Option<String>,
    pub item: BacklogItem,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct BacklogReviewResponse {
    pub ok: bool,
    pub item: BacklogItem,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct BacklogResponse {
    pub items: Vec<BacklogItem>,
    pub counts: BacklogCounts,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct BacklogMutationResponse {
    pub ok: bool,
    pub id: String,
    pub backlogged: Option<bool>,
    pub item: Option<BacklogItem>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DelegateRequest {
    pub parent_thread_id: String,
    /// Auto, a verified CLI (claude, codex, agy or gemini), qwen4, bonsai, colab or a registered loopback text endpoint.
    pub provider: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_kind: Option<DispatchTaskKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Text targets accept bounded prompts only. No worktree, edit grant, tools or MCP.
    pub text_only: Option<bool>,
    /// JSON Schema for the final reply. One read-only repair attempt when it does not match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk_level: Option<RiskLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_size: Option<ScopeSize>,
    #[serde(alias = "author", skip_serializing_if = "Option::is_none")]
    pub author_provider: Option<AuthorProvider>,
    #[serde(alias = "reviewer_provider", skip_serializing_if = "Option::is_none")]
    pub reviewer_family: Option<AuthorProvider>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touched_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touches_ml: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_context: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub client_request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "PermissionMode")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    /// Shared receiver project. Requires a named linked node and read-only permission.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_project_id: Option<String>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    /// Run that asked for this delegate; refused past `MAX_DELEGATION_DEPTH`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    /// Only `worker` is accepted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_role: Option<ExecutionRole>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_grant: Option<CapabilityGrant>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = crate::delegation_contract::MAX_SEAT_ID_BYTES))]
    pub seat_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_packet: Option<TaskPacket>,
}

/// Projection for linked workers. Local evidence and paths stay on the receiver.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerReceipt {
    pub status: crate::delegation_contract::ReceiptStatus,
    pub summary: String,
    pub duration_ms: Option<u64>,
}

/// Where a delegated run sits in its checkpoint chain. Read-only: the daemon writes it
/// with the run's own record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DelegateCheckpoint {
    /// Fresh children started from checkpoints up to and including this run.
    pub relaunch_count: u32,
    /// Run whose checkpoint started this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continued_from: Option<String>,
    /// Run started from this one's checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relaunched_as: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_checkpoint_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_sequence: Option<u32>,
    /// Context tokens in use when the latest checkpoint was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_tokens: Option<u64>,
    /// Stable code for why the chain stopped before the task finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_reason: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct Delegate {
    /// The computer that runs this delegate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_receipt: Option<PeerReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub id: String,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    pub state: String,
    pub updated_at: String,
    pub worktree: Option<String>,
    /// List rows only: the start of the task objective.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    pub summary: Option<String>,
    /// List rows only: `summary` is a preview. The whole text is on `/v1/delegates/{id}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_truncated: Option<bool>,
    pub restart_continuation: Option<Value>,
    #[serde(default)]
    pub execution_role: ExecutionRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    #[serde(default)]
    pub delegation_depth: Option<u8>,
    #[serde(default)]
    pub capability_grant: Option<CapabilityGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_packet: Option<TaskPacket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_receipt: Option<ResultReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<DelegateCheckpoint>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct DelegatesResponse {
    pub schema_version: u8,
    pub delegates: Vec<Delegate>,
    /// Paging fields are absent with `view=full`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_more: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct DelegateResponse {
    pub schema_version: u8,
    pub delegate: Delegate,
    pub command_plan: Option<Value>,
    pub isolation: Option<Value>,
    pub target_node: Option<String>,
    pub routing_reason: Option<String>,
    pub routing: Option<DelegateRouting>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct DelegateRouting {
    pub mode: String,
    pub provider: String,
    pub model: String,
    pub effort: Option<String>,
    pub target_node: String,
    pub reason: String,
    pub fallbacks_attempted: Vec<String>,
}
