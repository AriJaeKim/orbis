//! Scheduler, backlog and delegation wire types. Store validation stays in the daemon.
use crate::delegation_contract::{CapabilityGrant, ExecutionRole, ResultReceipt, TaskPacket};
use crate::dispatch::{AuthorProvider, DispatchTaskKind, RiskLevel, ScopeSize};
use crate::schedule_state::ScheduleMonitor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleCadence {
    Interval { interval_secs: u64 },
    Cron { expression: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleStatus {
    Active,
    Paused,
    Completed,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InitialScheduleStatus {
    Active,
    Paused,
}

impl TryFrom<&ScheduleStatus> for InitialScheduleStatus {
    type Error = &'static str;

    fn try_from(status: &ScheduleStatus) -> Result<Self, Self::Error> {
        match status {
            ScheduleStatus::Active => Ok(Self::Active),
            ScheduleStatus::Paused => Ok(Self::Paused),
            ScheduleStatus::Completed => Err("status must be active or paused"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    Console,
    Delegate,
    Direct,
}

/// Where a schedule occurrence goes, independent of [`ExecutionMode`] (how it runs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunRoute {
    /// Legacy behavior: `target_thread_id`, which defaults to `main-console`.
    #[default]
    Thread,
    /// A daemon-owned thread per schedule. Never falls back to `main-console`.
    WorkThread,
    /// No AI run: create or refresh one durable `todo` backlog item.
    Backlog,
}

impl RunRoute {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::Thread
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActionsMode {
    #[default]
    Off,
    Backlog,
    Review,
}

impl ActionsMode {
    #[must_use]
    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleCategory {
    Autopilot,
    // Dedicated wire values preserve both the editor origin and the loop group
    // in persisted, full and compact records without inferring either from a name.
    CustomLoopImprovement,
    CustomLoopAutopilot,
    ModelCalibration,
    #[default]
    Custom,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateScheduleRequest {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    /// Retire a temporary, paused single-run schedule after its run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_retire: bool,
    pub name: String,
    pub prompt: String,
    pub cadence: ScheduleCadence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<ScheduleCategory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<InitialScheduleStatus>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub client_request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u64>,
    #[serde(alias = "time_zone")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "ExecutionMode")]
    pub execution_mode: Option<ExecutionMode>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "RunRoute")]
    pub route: Option<RunRoute>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "ActionsMode")]
    pub actions_mode: Option<ActionsMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<ScheduleMonitor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backlog_repo: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub use_schedule_provider: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core_id: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub cadence: ScheduleCadence,
    pub category: ScheduleCategory,
    pub status: ScheduleStatus,
    pub execution_mode: ExecutionMode,
    pub run_count: u64,
    pub created_at_ms: i64,
    pub next_run_at_ms: Option<i64>,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Compact lists replace the full prompt with its length and preview.
    pub prompt: Option<String>,
    pub prompt_len: Option<usize>,
    pub prompt_preview: Option<String>,
    #[serde(flatten)]
    pub details: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct Scheduler {
    pub mode: String,
    pub executes: bool,
    pub degraded: bool,
    pub reason: Option<String>,
    pub last_tick: Option<Value>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ScheduleCounts {
    pub total: usize,
    pub active: usize,
    pub paused: usize,
    pub completed: usize,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct SchedulesResponse {
    pub schema_version: u8,
    pub schedules: Vec<Schedule>,
    pub compact: Option<bool>,
    pub counts: ScheduleCounts,
    pub scheduler: Scheduler,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ScheduleResponse {
    pub schema_version: u8,
    pub schedule: Schedule,
}

/// Clean grouping of Fleet Watch modular loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum LoopCategory {
    #[serde(rename = "improvement")]
    Improvement,
    #[serde(rename = "autopilot")]
    Autopilot,
}

impl LoopCategory {
    /// Parse a query parameter category filter.
    #[must_use]
    pub fn from_str_filter(value: &str) -> Option<Self> {
        match value {
            "improvement" => Some(Self::Improvement),
            "autopilot" => Some(Self::Autopilot),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct LoopEntry {
    pub id: String,
    pub name: String,
    pub category: String,
    pub enabled: bool,
    pub opted_in: bool,
    pub effective_active: bool,
    pub cadence: String,
    pub provider: String,
    pub prompt: String,
    pub updated_at_ms: i64,
    #[serde(flatten)]
    pub details: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct LoopGroups {
    pub improvement: Vec<LoopEntry>,
    pub autopilot: Vec<LoopEntry>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct LoopCatalogResponse {
    pub schema_version: u8,
    pub loops: Vec<LoopEntry>,
    pub groups: LoopGroups,
    pub scheduler: Scheduler,
    pub calibration: Value,
    pub updated_at_ms: i64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum LoopRequest {
    Run { id: String, run_now: True },
    Reset { id: String, reset: True },
    Edit(Box<LoopEdit>),
}

/// Command flags are literal true, unlike editable boolean settings.
#[derive(Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "bool", into = "bool")]
#[schemars(inline, extend("const" = true))]
pub struct True;

impl TryFrom<bool> for True {
    type Error = &'static str;

    fn try_from(value: bool) -> Result<Self, Self::Error> {
        value.then_some(Self).ok_or("expected true")
    }
}

impl From<True> for bool {
    fn from(_: True) -> Self {
        true
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "LoopEditFields")]
pub struct LoopEdit(LoopEditFields);

impl TryFrom<LoopEditFields> for LoopEdit {
    type Error = &'static str;

    fn try_from(fields: LoopEditFields) -> Result<Self, Self::Error> {
        if fields.enabled.is_none()
            && fields.cadence.is_none()
            && fields.provider.is_none()
            && fields.compute.is_none()
            && fields.actions_mode.is_none()
            && fields.name.is_none()
            && fields.prompt.is_none()
            && fields.category.is_none()
        {
            return Err("empty_loop_update");
        }
        Ok(Self(fields))
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline, extend("minProperties" = 2))]
struct LoopEditFields {
    pub id: String,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub enabled: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub cadence: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub compute: Option<Option<BTreeMap<String, Value>>>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "ActionsMode")]
    pub actions_mode: Option<ActionsMode>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub name: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub prompt: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "LoopCategory")]
    pub category: Option<LoopCategory>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum LoopResponse {
    Queued {
        schema_version: u8,
        ok: bool,
        queued: bool,
        id: String,
        occurrence_id: String,
    },
    Updated {
        schema_version: u8,
        ok: bool,
        r#loop: Box<LoopEntry>,
        groups: LoopGroups,
        scheduler: Scheduler,
        updated_at_ms: i64,
    },
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BacklogEntry {
    #[serde(alias = "project_id")]
    pub repo: String,
    #[serde(alias = "prompt")]
    pub title: String,
    pub priority: Option<String>,
    pub status: Option<String>,
    pub owner: Option<String>,
    pub source: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub pr_number: Option<i64>,
    pub head_sha: Option<String>,
    pub notes: Option<String>,
    /// Groups the tasks of one slice for claim-next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slice_id: Option<String>,
    /// Item this task was split from. Set when the task is created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Repository-relative paths. Tasks with overlapping paths are never leased together.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_scope: Vec<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum BacklogRequest {
    Create(Box<BacklogEntry>),
    Transition { id: String, action: String },
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BacklogItem {
    pub id: String,
    #[serde(flatten)]
    pub entry: BacklogEntry,
    pub created_at: String,
    pub updated_at: String,
    pub terminal_receipt_json: Option<Value>,
    /// Computer that holds the lease. Host, worker and expiry are absent when unclaimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_owner_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_expires_at: Option<String>,
    /// Pull request reported when the task was completed. Kept after the lease ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_pr_url: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct BacklogCounts {
    pub total: i64,
    pub by_status: BTreeMap<String, i64>,
    pub by_priority: BTreeMap<String, i64>,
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
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    ReadOnly,
    Supervised,
    AutoAcceptEdits,
    Auto,
    FullAccess,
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
