//! Wire schemas and bounds for the unified cross-provider thread mailbox (`/v1/messages`).
#![forbid(unsafe_code)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MESSAGES: &str = "/v1/messages";
pub const MESSAGE_ACK: &str = "/v1/messages/{id}/ack";

/// Maximum accepted message body size in UTF-8 bytes (4 KiB).
pub const MAX_BODY_BYTES: usize = 4 * 1024;
/// Maximum accepted message subject size in UTF-8 bytes.
pub const MAX_SUBJECT_BYTES: usize = 256;
/// Maximum number of reference strings per message envelope.
pub const MAX_REFS: usize = 32;
/// Maximum length of a single reference string in UTF-8 bytes.
pub const MAX_REF_BYTES: usize = 256;
/// Maximum length of an idempotency deduplication key in ASCII bytes.
pub const MAX_DEDUPE_KEY_BYTES: usize = 128;
/// Maximum length of a sender or recipient address in ASCII bytes.
pub const MAX_ADDRESS_BYTES: usize = 128;
/// Default and maximum number of envelopes returned by one `GET /v1/messages`.
pub const DEFAULT_POLL_LIMIT: usize = 50;
pub const MAX_POLL_LIMIT: usize = 200;

/// Validate a sender or recipient address (`orbis:<id>`, `t3:<raw>`, `delegate:<id>`, or safe id).
#[must_use]
pub fn is_valid_address(addr: &str) -> bool {
    if addr.is_empty() || addr.len() > MAX_ADDRESS_BYTES {
        return false;
    }
    if addr == "." || addr.contains("..") || addr.contains('%') {
        return false;
    }
    addr.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
        && addr
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Validate an optional caller-supplied deduplication key.
#[must_use]
pub fn is_valid_dedupe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_DEDUPE_KEY_BYTES
        && key != "."
        && !key.contains("..")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

/// Canonical message kind across all providers and surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Note,
    Handoff,
    BookmarkRef,
    Status,
    Completion,
    PrUpdate,
}

impl MessageKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Handoff => "handoff",
            Self::BookmarkRef => "bookmark_ref",
            Self::Status => "status",
            Self::Completion => "completion",
            Self::PrUpdate => "pr_update",
        }
    }
}

/// Delivery urgency for a mailbox message.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageUrgency {
    #[default]
    Queue,
    Steer,
    Urgent,
}

impl MessageUrgency {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Steer => "steer",
            Self::Urgent => "urgent",
        }
    }
}

/// Lifecycle state of a persisted mailbox message envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageState {
    Queued,
    // Equal-width v1 sidecar spelling. The public wire value stays "delivered".
    #[serde(alias = "served")]
    Delivered,
    Acked,
    Refused,
}

impl MessageState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Acked => "acked",
            Self::Refused => "refused",
        }
    }
}

/// Canonical persisted mailbox envelope (tolerant on disk for forward compatibility).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageEnvelope {
    pub id: String,
    pub seq: u64,
    pub ts: String,
    pub from: String,
    pub to: String,
    pub kind: MessageKind,
    #[serde(default)]
    pub urgency: MessageUrgency,
    pub subject: String,
    pub body: String,
    #[serde(default)]
    pub refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
    /// Effective ML context, including inherited reply and sender signals.
    #[serde(default = "default_ml_tainted_true")]
    pub ml_tainted: bool,
    /// Sent from a signed-in browser session. A local bearer token never sets this.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub operator_originated: bool,
    /// Automatic delivery stopped, or an operator replayed or discarded it. The
    /// original request must not be sent again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delivery_stopped: bool,
    pub state: MessageState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal_reason: Option<String>,
}

// Legacy v1 envelopes can lack ancestry information. Always persist explicit false.
fn default_ml_tainted_true() -> bool {
    true
}

/// Inbound request DTO for `POST /v1/messages`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendMessageRequest {
    /// Optional claimed sender identity. Verified against authenticated caller context;
    /// mismatches are rejected with 403 Forbidden. When omitted, the server stamps it.
    #[serde(default)]
    pub from: Option<String>,
    pub to: String,
    pub kind: MessageKind,
    #[serde(default)]
    pub urgency: MessageUrgency,
    pub subject: String,
    pub body: String,
    #[serde(default)]
    pub refs: Vec<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub dedupe_key: Option<String>,
    /// Explicit ML taint flag. An explicit `false` never masks other ML signals.
    #[serde(default)]
    pub ml_tainted: Option<bool>,
}

/// Optional empty request body for `POST /v1/messages/{id}/ack`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AckMessageRequest {}

/// Response body for `POST /v1/messages`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SendMessageResponse {
    pub schema_version: u8,
    pub message: MessageEnvelope,
    pub deduplicated: bool,
}

/// HTTP 409 from a refused send. The receipt contains no message content.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct RefusedMessageResponse {
    pub schema_version: u8,
    pub error: crate::payload::ErrorDetail,
    pub receipt: MessageEnvelope,
}

/// Response body for `GET /v1/messages`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PollMessagesResponse {
    pub schema_version: u8,
    pub messages: Vec<MessageEnvelope>,
    pub latest_sequence: u64,
    pub discarded_through: u64,
    pub next_since: u64,
    pub has_more: bool,
}

/// Response body for `POST /v1/messages/{id}/ack`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AckMessageResponse {
    pub schema_version: u8,
    pub message: MessageEnvelope,
    pub already_acked: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_v1_envelope_fails_closed_but_explicit_false_round_trips() {
        let mut envelope: MessageEnvelope = serde_json::from_value(serde_json::json!({
            "id": "msg-1", "seq": 1, "ts": "2026-12-20T00:00:00Z",
            "from": "sender", "to": "target", "kind": "note",
            "subject": "hi", "body": "hello", "state": "queued"
        }))
        .unwrap();
        assert!(envelope.ml_tainted);
        envelope.ml_tainted = false;
        let bytes = serde_json::to_vec(&envelope).unwrap();
        assert_eq!(
            serde_json::from_slice::<MessageEnvelope>(&bytes).unwrap(),
            envelope
        );
    }

    #[test]
    fn address_and_dedupe_validation_rejects_traversal_and_oversize() {
        for valid in [
            "main-console",
            "orbis:main-console",
            "t3:mcp:launch:abc123",
            "delegate:run_1",
            "_agent.1",
        ] {
            assert!(is_valid_address(valid), "{valid}");
        }
        for invalid in [
            "",
            ".",
            "..",
            "a..b",
            "a/b",
            "a%3Ab",
            "-leading-dash",
            &"a".repeat(MAX_ADDRESS_BYTES + 1),
        ] {
            assert!(!is_valid_address(invalid), "{invalid}");
        }
        assert!(is_valid_dedupe_key("handoff:pr-567_v1.0"));
        assert!(!is_valid_dedupe_key(""));
        assert!(!is_valid_dedupe_key("a..b"));
        assert!(!is_valid_dedupe_key("a/b"));
        assert!(!is_valid_dedupe_key(&"k".repeat(MAX_DEDUPE_KEY_BYTES + 1)));
    }
}
