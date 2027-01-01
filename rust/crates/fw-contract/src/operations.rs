//! Wire schemas for thread, prompt, search and manual work operations.
use crate::{
    delegation_contract::TaskPacket,
    thread_api::Nullable,
    work::{BacklogItem, Schedule},
};
use schemars::JsonSchema;
use serde_json::Value;

#[derive(JsonSchema)]
pub struct FleetScorecardResponse {
    pub schema_version: u32,
    pub window: Value,
    pub data_completeness: Value,
    pub kpis: Value,
    pub cycle_time_minutes: Value,
    pub review_turnaround_minutes: Value,
    pub breakdown: Vec<Value>,
}

#[derive(serde::Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PushRegister {
    pub device_id: String,
    pub endpoint_url: String,
    pub token: String,
}

#[derive(serde::Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PushUnregister {
    pub device_id: String,
}

#[derive(serde::Serialize, JsonSchema)]
pub struct PushResponse {
    pub ok: bool,
}

#[derive(Default, serde::Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EstopRequest {
    pub reason: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct EstopStatus {
    pub active: bool,
    pub corrupt: bool,
    pub reason: Option<String>,
    pub activated_at: Option<String>,
    pub activated_by: Option<String>,
    pub scope: String,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadRagQuery {
    #[serde(default)]
    pub source: Option<String>,
    pub query: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_delegates: Option<bool>,
}

#[derive(JsonSchema)]
pub struct ThreadRagHit {
    pub source: String,
    pub kind: String,
    pub thread_id: String,
    pub thread_title: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegate_id: Option<String>,
    pub role: String,
    pub created_at: String,
    pub score: f64,
    pub matched_terms: Vec<String>,
    pub snippet: String,
}

#[derive(JsonSchema)]
pub struct ThreadRagSearchResult {
    pub schema_version: u8,
    pub ok: bool,
    pub query: String,
    pub indexed_threads: usize,
    pub indexed_messages: usize,
    pub indexed_delegates: usize,
    pub total_matches: usize,
    pub hits: Vec<ThreadRagHit>,
}

#[derive(JsonSchema)]
pub enum RagEngineType {
    #[serde(rename = "hybrid_bge_small")]
    HybridBgeSmall,
    #[serde(rename = "binary_compact_1bit")]
    BinaryCompact1Bit,
    #[serde(rename = "fts5_keyword_only")]
    Fts5KeywordOnly,
    #[serde(rename = "external_http")]
    ExternalHttp,
    #[serde(rename = "tree_index")]
    TreeIndex,
    #[serde(rename = "hybrid")]
    Hybrid,
    #[serde(rename = "off")]
    Off,
}

#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExternalRagAdapter {
    Generic,
    Qdrant,
    Chroma,
}

#[derive(JsonSchema)]
pub struct BgeModelAvailability {
    pub ready: bool,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_dir: Option<String>,
    pub model_file_present: bool,
    pub tokenizer_file_present: bool,
    pub ort_runtime_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_hint: Option<String>,
}

#[derive(JsonSchema)]
pub struct ExternalRagProbeResult {
    pub reachable: bool,
    pub adapter: ExternalRagAdapter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(JsonSchema)]
pub struct RagEngineOption {
    pub id: RagEngineType,
    pub label: String,
    pub description: String,
    pub requires_url: bool,
    pub is_default: bool,
}

#[derive(JsonSchema)]
pub struct RagEngineConfig {
    pub schema_version: u8,
    pub engine: RagEngineType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_adapter: Option<ExternalRagAdapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_timeout_ms: Option<u64>,
    #[serde(default)]
    pub send_local_bge_query_vector: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bge_model_dir: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RagEngineUpdate {
    pub engine: RagEngineType,
    #[serde(default)]
    pub external_url: Option<String>,
    #[serde(default)]
    pub external_adapter: Option<ExternalRagAdapter>,
    #[serde(default)]
    pub external_api_key_env: Option<String>,
    #[serde(default)]
    pub external_collection: Option<String>,
    #[serde(default)]
    pub external_timeout_ms: Option<u64>,
    #[serde(default)]
    pub send_local_bge_query_vector: Option<bool>,
    #[serde(default)]
    pub bge_model_dir: Option<String>,
}

#[derive(JsonSchema)]
pub struct RagEngineResponse {
    pub schema_version: u8,
    pub engine: RagEngineType,
    pub external_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_adapter: Option<ExternalRagAdapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_timeout_ms: Option<u64>,
    #[serde(default)]
    pub send_local_bge_query_vector: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bge_model_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bge_status: Option<BgeModelAvailability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_health: Option<ExternalRagProbeResult>,
    pub updated_at_ms: i64,
    pub config: RagEngineConfig,
    pub choices: Vec<RagEngineOption>,
}

#[derive(JsonSchema)]
pub struct RagEngineUpdated {
    #[serde(flatten)]
    pub state: RagEngineResponse,
    pub ok: bool,
}

#[derive(JsonSchema)]
pub struct ThreadMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

#[derive(JsonSchema)]
pub struct ThreadClearEvent {
    pub cleared_at: String,
    pub cleared_count: usize,
    pub handoff_message_id: String,
}

#[derive(JsonSchema)]
pub struct ThreadRecord {
    /// The computer that runs this thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    pub id: String,
    pub title: String,
    pub provider: String,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
    pub messages: Vec<ThreadMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clear_events: Vec<ThreadClearEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_ceiling: Option<String>,
    /// False with `supervised`: the starting value, which does not limit background
    /// CLI runs. False with `read_only`: the saved ceiling is missing or invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_ceiling_user_selected: Option<bool>,
    /// Saved reasoning effort. Absent uses the model default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub settled: bool,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub archived: bool,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadPatch {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub permission_ceiling: Option<String>,
    /// Omit to keep the saved level. Null or "" restores the model default.
    #[serde(default, deserialize_with = "super::present")]
    pub effort: Option<Option<String>>,
    pub title: Option<String>,
    pub pinned: Option<bool>,
    pub settled: Option<bool>,
    pub starred: Option<bool>,
    pub archived: Option<bool>,
}

/// A thread to create, with the defaults of `POST /v1/threads`.
#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PromptThreadCreate {
    /// Omitted: derived from `client_request_id`, else `prompt_id`, so a retry finds the same thread.
    pub id: Option<String>,
    pub title: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub project_id: Option<String>,
    /// Null or "" uses the model default.
    pub effort: Option<String>,
    /// Text stored as the first user message. Omitted: the prompt.
    pub initial_message: Option<String>,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PromptRequest {
    #[serde(default)]
    pub target_node: Option<String>,
    #[serde(default, rename = "async")]
    pub asynchronous: bool,
    #[serde(default)]
    #[schemars(with = "String", extend("pattern" = "^[A-Za-z0-9._-]{1,128}$"))]
    pub client_request_id: Option<String>,
    #[serde(default)]
    pub core_id: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default)]
    pub history: Option<Vec<Value>>,
    #[serde(default)]
    pub resolved_model: Option<String>,
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub clarify: Option<bool>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub read_only: Option<bool>,
    #[serde(default)]
    pub prompt_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Create this thread and run the prompt in it. Replaces `thread_id`; safe to retry.
    #[serde(default)]
    pub create_thread: Option<PromptThreadCreate>,
    #[serde(default)]
    pub record_in_thread: bool,
    #[serde(default)]
    pub log_in_thread: bool,
    #[serde(default)]
    pub touched_paths: Vec<String>,
    #[serde(default)]
    pub touches_ml: Option<bool>,
    #[serde(default)]
    pub prompt_context: Option<String>,
    #[serde(default)]
    pub task_packet: Option<TaskPacket>,
    #[serde(default)]
    pub ad_hoc: Option<bool>,
    #[serde(default)]
    pub save_to_backlog: Option<bool>,
    #[serde(default)]
    pub rag_auto_inject: Option<bool>,
    #[serde(default)]
    pub device_tier: Option<String>,
    #[serde(default)]
    pub delegate_mode: Option<String>,
    #[serde(default)]
    pub max_agents: Option<String>,
    /// Delivery when the thread is already running a turn: add to it, or stop it first.
    #[serde(default)]
    #[schemars(with = "String", extend("enum" = ["steer", "interrupt"]))]
    pub delivery_mode: Option<String>,
}

#[derive(JsonSchema)]
pub struct ThreadResponse {
    /// Running subthreads, then the newest finished ones, as shortened list rows.
    /// Older ones need `subthreads_cursor`. Absent when preview or a delegate
    /// opt-out is requested without a subthread parameter.
    pub delegates: Option<Vec<crate::work::Delegate>>,
    /// Exact number of subthreads, including those not listed.
    pub subthread_total: Option<usize>,
    pub subthread_running: Option<usize>,
    pub subthreads_has_more: Option<bool>,
    pub subthreads_next_cursor: Option<String>,
    /// True when the transcript was read but the delegate lookup failed.
    #[serde(default)]
    #[schemars(with = "bool", extend("const" = true))]
    pub delegates_unavailable: Option<bool>,
    pub schema_version: u8,
    pub thread: ThreadRecord,
    #[schemars(extend("pattern" = "^([0-9a-f]{2})+$"))]
    pub older_cursor: Option<String>,
    pub has_more: Option<bool>,
    pub preview: Option<bool>,
    pub content_truncated: Option<bool>,
}

#[derive(JsonSchema)]
pub struct ThreadMetadata {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_ceiling: Option<String>,
    /// False with `supervised`: the starting value, which does not limit background
    /// CLI runs. False with `read_only`: the saved ceiling is missing or invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_ceiling_user_selected: Option<bool>,
    /// Null means the model default.
    pub effort: Nullable<String>,
    pub id: String,
    pub title: String,
    pub pinned: bool,
    pub settled: bool,
    pub starred: bool,
    pub archived: bool,
}

#[derive(JsonSchema)]
pub struct ThreadPatched {
    pub schema_version: u8,
    pub thread: ThreadMetadata,
}

#[derive(JsonSchema)]
pub struct ThreadDeleted {
    pub schema_version: u8,
    pub ok: bool,
}

#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdHocStatus {
    Running,
    Completed,
    Failed,
}

#[derive(JsonSchema)]
pub struct AdHocThreadRecord {
    pub id: String,
    pub prompt_id: String,
    pub prompt_preview: String,
    pub project: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub status: AdHocStatus,
    pub reply: Option<String>,
    pub error: Option<String>,
    pub category: Option<String>,
    pub is_high_risk: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub duration_ms: Option<u64>,
}

/// A journal replay can return a phase before a reply exists.
#[derive(JsonSchema)]
#[serde(untagged)]
pub enum PromptResponse {
    Completed {
        ok: bool,
        reply: String,
        provider: String,
        model: String,
        latency_ms: u64,
        prompt_id: Option<String>,
        thread_id: Option<String>,
        usage: Option<Value>,
        rag: Option<Value>,
        rag_trace: Option<Value>,
        attempts: Option<Vec<Value>>,
        thread_run_settlement_pending: Option<bool>,
        thread_reply_truncated: Option<bool>,
        applied_steers: Option<Vec<Value>>,
        ack_required: Option<bool>,
        drained_steers: Option<Vec<Value>>,
        carried_steers: Option<usize>,
        pending_steers: Option<usize>,
        auto_classification: Option<Value>,
        rag_context_preview: Option<String>,
        /// `started` when the request set `delivery_mode`.
        delivered_mode: Option<String>,
    },
    /// The message joined a running turn (`steered`) or waits for the agent (`queued`).
    Delivered {
        ok: bool,
        schema_version: u8,
        #[schemars(extend("enum" = ["steered", "queued"]))]
        delivered_mode: String,
        steer_id: String,
        prompt_id: Option<String>,
        steer: Value,
        queued_count: usize,
        target_active: bool,
        delivery: String,
    },
    Backlogged {
        ok: bool,
        backlogged: bool,
        item: BacklogItem,
        id: String,
    },
    Detached {
        ok: bool,
        detached: bool,
        ad_hoc: bool,
        thread_id: String,
        prompt_id: String,
        status: AdHocStatus,
        provider: String,
        model: Option<String>,
        thread: AdHocThreadRecord,
    },
    Replay {
        schema_version: u8,
        prompt_id: String,
        phase: String,
        replayed: bool,
        run_id: Option<String>,
        ok: Option<bool>,
        reply: Option<String>,
    },
}

#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloseStatus {
    Done,
    Dropped,
}

#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptKind {
    MergedPr,
    AlreadyMergedHistory,
    DroppedByOwner,
    SupersededBy,
    /// Written by the lease holder's complete request. Close does not accept it.
    CompletedByClaim,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TerminalReceipt {
    pub kind: ReceiptKind,
    pub reference: String,
    #[schemars(extend("format" = "date-time"))]
    pub at: String,
    pub note: String,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseBacklogRequest {
    /// Required for a claimed item. Must match its live claim epoch.
    pub claim_fence_epoch: Option<i64>,
    /// Done requires merged_pr or already_merged_history. Dropped requires
    /// dropped_by_owner or superseded_by.
    pub status: CloseStatus,
    /// The daemon also accepts terminal_receipt and terminal_receipt_json.
    pub receipt: TerminalReceipt,
}

#[derive(JsonSchema)]
pub struct BacklogClosed {
    pub ok: bool,
    pub id: String,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunScheduleRequest {}

#[derive(JsonSchema)]
pub struct ScheduleQueued {
    pub schema_version: u8,
    pub schedule: Schedule,
    pub queued: bool,
    pub run_status: String,
    pub occurrence_id: Option<String>,
}
