//! Wire types for parent turn settlement and its durable dependencies.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Canonical route of the read-only settlement view.
pub const TURN_SETTLEMENT: &str = "/v1/turns/settlement";

/// What a parent turn waits on.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyKind {
    /// A delegated child run. `dep_id` is the delegate run id (`delegate_id`).
    ChildDelegate,
    /// A runtime request waiting for input. `dep_id` is the request id.
    RuntimeRequest,
    /// A watched pull request. `dep_id` is the watch id.
    PrWatch,
}

impl DependencyKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ChildDelegate => "child_delegate",
            Self::RuntimeRequest => "runtime_request",
            Self::PrWatch => "pr_watch",
        }
    }
}

/// `pending -> delivered -> consumed`. `cancelled` and `lost` are terminal.
/// `delivered` means the result reached the parent's inbox; only `consumed`
/// means the parent used it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyStatus {
    Pending,
    Delivered,
    Consumed,
    Cancelled,
    Lost,
}

impl DependencyStatus {
    /// True while the dependency keeps its parent from settling.
    #[must_use]
    pub const fn blocks(self) -> bool {
        matches!(self, Self::Pending | Self::Delivered)
    }
}

/// Whether a parent turn or thread may settle.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettlementState {
    Settled,
    WaitingForDependencies,
    WaitingForInput,
}

/// One durable dependency row. `status` already reflects reconciliation: a pending
/// child whose thread was interrupted, or one past the bounded wait, reads `lost`.
#[derive(Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct TurnDependency {
    pub parent_thread_id: String,
    pub parent_prompt_id: String,
    pub dep_kind: DependencyKind,
    pub dep_id: String,
    pub status: DependencyStatus,
    pub created_at: String,
    pub updated_at: String,
}

/// Settlement of one thread, or of one prompt turn when `prompt_id` is given.
#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct TurnSettlementResponse {
    pub ok: bool,
    pub schema_version: u8,
    pub thread_id: String,
    pub prompt_id: Option<String>,
    pub state: SettlementState,
    pub can_settle: bool,
    pub dependencies: Vec<TurnDependency>,
    /// Runtime requests bound to this thread or prompt still `waiting_for_input`.
    pub waiting_runtime_requests: Vec<String>,
    /// More dependency rows exist than were returned. Settlement counts them all.
    pub truncated: bool,
}
