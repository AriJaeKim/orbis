//! Wire types for the durable turn lifecycle event cursor.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Canonical route of the read-only event cursor.
pub const TURN_EVENTS: &str = "/v1/turns/events";

/// Lifecycle transition recorded for a prompt turn or a restart continuation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEventKind {
    Accepted,
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
    ContinuationScheduled,
    ContinuationHalted,
}

/// Event detail: codes and counters only, never prompt or reply text. A key the event kind
/// does not use is absent or null. An unknown quota reading is null, never zero.
#[derive(Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct TurnEventPayload {
    /// Terminal error code of a failed, cancelled or interrupted turn.
    #[serde(default)]
    pub error: Option<String>,
    /// Why a continuation halted.
    #[serde(default)]
    pub reason: Option<String>,
    /// Provider whose quota reading or hold halted a continuation.
    #[serde(default)]
    pub provider: Option<String>,
    /// Quota use in percent when a continuation halted.
    #[serde(default)]
    pub quota_pct: Option<f64>,
    /// Restarts in a row for this thread, counting this continuation.
    #[serde(default)]
    pub consecutive_restarts: Option<u32>,
}

/// One durable event. `seq` only grows and is never reused.
#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct TurnEvent {
    pub seq: i64,
    pub thread_id: Option<String>,
    pub prompt_id: Option<String>,
    pub kind: TurnEventKind,
    pub payload: Option<TurnEventPayload>,
    pub created_at: String,
}

/// One page, oldest first. Pass `next_after_seq` as the next `after_seq`.
#[derive(Debug, Deserialize, JsonSchema, Serialize)]
pub struct TurnEventsResponse {
    pub ok: bool,
    pub schema_version: u8,
    pub events: Vec<TurnEvent>,
    pub next_after_seq: i64,
    pub has_more: bool,
}
