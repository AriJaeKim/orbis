//! Wire schemas for the mailbox delivery ledger, dead targets and loop guard
//! (`/v1/messages/deliveries`, `/v1/messages/dead-targets`, `/v1/messages/loop-guard`).
//!
//! No type here carries message text, credentials or a raw upstream error.
#![forbid(unsafe_code)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const DELIVERIES: &str = "/v1/messages/deliveries";
pub const DELIVERY_REPLAY: &str = "/v1/messages/deliveries/{id}/replay";
pub const DELIVERY_DISCARD: &str = "/v1/messages/deliveries/{id}/discard";
pub const DEAD_TARGETS: &str = "/v1/messages/dead-targets";
pub const DEAD_TARGETS_CLEAR: &str = "/v1/messages/dead-targets/clear";
pub const LOOP_GUARD: &str = "/v1/messages/loop-guard";

/// Default number of rows returned by one `GET /v1/messages/deliveries`.
pub const DEFAULT_DELIVERIES_LIMIT: usize = 50;
/// Maximum number of rows returned by one `GET /v1/messages/deliveries`.
pub const MAX_DELIVERIES_LIMIT: usize = 200;

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $wire:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant,)+ }

        impl $name {
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire,)+ }
            }

            #[must_use]
            pub fn parse(value: &str) -> Option<Self> {
                match value { $($wire => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

wire_enum! {
    /// Lifecycle of one delivery obligation.
    DeliveryState {
        Pending => "pending",
        Attempting => "attempting",
        RetryWait => "retry_wait",
        Unconfirmed => "unconfirmed",
        Delivered => "delivered",
        DeadLetter => "dead_letter",
        Cancelled => "cancelled",
    }
}

wire_enum! {
    /// Closed set of reasons for the latest transition of an obligation.
    DeliveryCode {
        Offline => "offline",
        WaitingForAnswer => "waiting_for_answer",
        NotAuthorized => "not_authorized",
        ThreadArchived => "thread_archived",
        ThreadDeleted => "thread_deleted",
        ProjectArchived => "project_archived",
        ProjectDeleted => "project_deleted",
        Restricted => "restricted",
        NotSendable => "not_sendable",
        RequestConflict => "request_conflict",
        Unconfirmed => "unconfirmed",
        SendFailed => "send_failed",
        OwnerLost => "owner_lost",
        AuthHold => "auth_hold",
        Expired => "expired",
        MessageGone => "message_gone",
        Discarded => "discarded",
        Superseded => "superseded",
    }
}

wire_enum! {
    /// Whether the ledger could be read. Counts are null when it could not.
    DeliveryLedgerStatus {
        Ok => "ok",
        Unavailable => "unavailable",
    }
}

wire_enum! {
    /// Why automated delivery to a target or provider is paused.
    DeliveryHoldReason {
        Authentication => "authentication",
        Billing => "billing",
    }
}

/// One delivery obligation. Never contains the message subject or body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveryRecord {
    pub id: String,
    pub seq: u64,
    pub transport: String,
    pub message_id: String,
    pub target: String,
    pub generation: u32,
    pub state: DeliveryState,
    pub attempts: u32,
    pub last_code: Option<DeliveryCode>,
    /// The recipient may already have received this message once.
    pub possible_duplicate: bool,
    pub next_attempt_ms: Option<i64>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// Rows per state. A null count is unknown and must not be shown as zero.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveryCounts {
    pub pending: Option<u64>,
    pub attempting: Option<u64>,
    pub retry_wait: Option<u64>,
    pub unconfirmed: Option<u64>,
    pub delivered: Option<u64>,
    pub dead_letter: Option<u64>,
    pub cancelled: Option<u64>,
}

/// Response body for `GET /v1/messages/deliveries`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveriesResponse {
    pub schema_version: u32,
    pub ledger: DeliveryLedgerStatus,
    pub counts: DeliveryCounts,
    /// Newest first.
    pub deliveries: Vec<DeliveryRecord>,
    /// Pass as `before` to read the next older page.
    pub next_before: Option<u64>,
}

/// Request body for `POST /v1/messages/deliveries/{id}/replay`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryReplayRequest {
    /// Required for an unconfirmed delivery, which may have already arrived.
    #[serde(default)]
    pub accept_possible_duplicate: bool,
}

/// Optional empty request body for `POST /v1/messages/deliveries/{id}/discard`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryDiscardRequest {}

/// Response body for the replay and discard actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveryActionResponse {
    pub schema_version: u32,
    pub delivery: DeliveryRecord,
}

/// A target whose thread or project was positively read as archived or deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeadTarget {
    pub target: String,
    pub code: DeliveryCode,
    pub first_seen_ms: i64,
    pub last_checked_ms: i64,
}

/// Response body for `GET /v1/messages/dead-targets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeadTargetsResponse {
    pub schema_version: u32,
    pub ledger: DeliveryLedgerStatus,
    /// Null when the ledger could not be read.
    pub targets: Option<Vec<DeadTarget>>,
}

/// Request body for `POST /v1/messages/dead-targets/clear`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeadTargetsClearRequest {
    /// Clear one target. Omit to clear every dead target.
    #[serde(default)]
    pub target: Option<String>,
}

/// Response body for `POST /v1/messages/dead-targets/clear`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeadTargetsClearResponse {
    pub schema_version: u32,
    pub cleared: u64,
}

/// Limits for reply chains, repeated payloads and authentication holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopGuardSettings {
    #[schemars(range(min = 10, max = 86_400))]
    pub chain_window_s: u32,
    #[schemars(range(min = 1, max = 1_000))]
    pub max_chain_hops: u32,
    #[schemars(range(min = 10, max = 86_400))]
    pub repeat_window_s: u32,
    #[schemars(range(min = 1, max = 100))]
    pub max_identical_payloads: u32,
    #[schemars(range(min = 10, max = 86_400))]
    pub auth_hold_s: u32,
}

impl Default for LoopGuardSettings {
    fn default() -> Self {
        Self {
            chain_window_s: 600,
            max_chain_hops: 32,
            repeat_window_s: 300,
            max_identical_payloads: 2,
            auth_hold_s: 900,
        }
    }
}

impl LoopGuardSettings {
    #[must_use]
    pub fn valid(&self) -> bool {
        let window = 10..=86_400;
        window.contains(&self.chain_window_s)
            && window.contains(&self.repeat_window_s)
            && window.contains(&self.auth_hold_s)
            && (1..=1_000).contains(&self.max_chain_hops)
            && (1..=100).contains(&self.max_identical_payloads)
    }
}

/// One active authentication or billing hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveryHold {
    /// `*` covers every target that runs on the provider.
    pub target: String,
    pub provider: String,
    pub reason: DeliveryHoldReason,
    pub until_ms: i64,
}

/// Response body for `GET` and `PUT /v1/messages/loop-guard`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopGuardResponse {
    pub schema_version: u32,
    pub ledger: DeliveryLedgerStatus,
    /// Null when the ledger could not be read. The defaults then apply.
    pub settings: Option<LoopGuardSettings>,
    /// Null when the ledger could not be read.
    pub holds: Option<Vec<DeliveryHold>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_match_serde_and_parse_back() {
        for state in [DeliveryState::RetryWait, DeliveryState::DeadLetter] {
            assert_eq!(serde_json::to_value(state).unwrap(), state.as_str());
            assert_eq!(DeliveryState::parse(state.as_str()), Some(state));
        }
        for code in [DeliveryCode::WaitingForAnswer, DeliveryCode::AuthHold] {
            assert_eq!(serde_json::to_value(code).unwrap(), code.as_str());
            assert_eq!(DeliveryCode::parse(code.as_str()), Some(code));
        }
        assert_eq!(DeliveryCode::parse("raw upstream text"), None);
    }

    #[test]
    fn loop_guard_settings_are_bounded() {
        let defaults = LoopGuardSettings::default();
        assert!(defaults.valid());
        assert!(!LoopGuardSettings { max_chain_hops: 0, ..defaults }.valid());
        assert!(!LoopGuardSettings { max_identical_payloads: 0, ..defaults }.valid());
        assert!(!LoopGuardSettings { chain_window_s: 86_401, ..defaults }.valid());
    }
}
