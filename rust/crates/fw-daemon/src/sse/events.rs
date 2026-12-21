use super::*;

/// Typed live events emitted by the Fleet Watch daemon over SSE.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    /// Incremental assistant or thread message delta.
    ThreadMessageDelta {
        thread_id: String,
        message_id: String,
        delta: String,
        #[serde(default)]
        done: bool,
    },
    /// Lifecycle transition for a delegated child task.
    DelegateStateChanged {
        task_id: String,
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Updated local daemon usage/status reading (sanitized before broadcast).
    LocalReadingUpdated {
        snapshot: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_at: Option<String>,
    },
    /// Terminal advisory. Only validated peer origins may appear on the wire.
    DaemonDraining { reason: String, peers: Vec<String> },
    /// Liveness heartbeat carrying an RFC 3339 UTC timestamp.
    Heartbeat { timestamp: String },
    /// A native harness prompt was accepted and dispatched. Never carries prompt text.
    /// `model` is the target's operator-configured canonical name or the fixed label
    /// `override`, never a caller-supplied string.
    HarnessPromptStarted {
        request_id: String,
        target: String,
        model: String,
    },
    /// A native harness prompt finished. `outcome` is `ok` or a fixed error code; never
    /// carries prompt or completion text.
    HarnessPromptFinished {
        request_id: String,
        target: String,
        model: String,
        outcome: String,
        elapsed_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        upstream_status: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completion_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_tokens: Option<u64>,
    },
}

/// Stable entity key tracked by the bounded SSE delta resume ring.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DeltaKey {
    /// Streaming thread message delta (`thread:<thread_id>`).
    Thread(String),
    /// Delegated child task lifecycle transition (`delegate:<task_id>`).
    Delegate(String),
    /// Local daemon status/meter snapshot (`reading:local`).
    LocalReading,
    /// Native harness prompt lifecycle (`harness:<request_id>`).
    HarnessRequest(String),
}

impl DeltaKey {
    /// Canonical string representation (`thread:<id>`, `delegate:<id>`, `reading:local`, `harness:<id>`).
    pub fn as_key_string(&self) -> String {
        match self {
            Self::Thread(id) => format!("thread:{id}"),
            Self::Delegate(id) => format!("delegate:{id}"),
            Self::LocalReading => "reading:local".to_owned(),
            Self::HarnessRequest(id) => format!("harness:{id}"),
        }
    }
}

impl LiveEvent {
    /// Entity key for the bounded SSE delta resume map, or `None` for stateless heartbeats.
    pub fn delta_key(&self) -> Option<DeltaKey> {
        match self {
            Self::ThreadMessageDelta { thread_id, .. } => Some(DeltaKey::Thread(thread_id.clone())),
            Self::DelegateStateChanged { task_id, .. } => Some(DeltaKey::Delegate(task_id.clone())),
            Self::LocalReadingUpdated { .. } => Some(DeltaKey::LocalReading),
            Self::Heartbeat { .. } | Self::DaemonDraining { .. } => None,
            Self::HarnessPromptStarted { request_id, .. }
            | Self::HarnessPromptFinished { request_id, .. } => {
                Some(DeltaKey::HarnessRequest(request_id.clone()))
            }
        }
    }

    pub(super) fn domain(&self) -> &'static str {
        match self {
            Self::ThreadMessageDelta { .. } => "thread",
            Self::DelegateStateChanged { .. } => "delegate",
            Self::LocalReadingUpdated { .. } => "reading",
            Self::DaemonDraining { .. } => "daemon",
            Self::Heartbeat { .. } => "heartbeat",
            Self::HarnessPromptStarted { .. } | Self::HarnessPromptFinished { .. } => "harness",
        }
    }

    /// Deterministic SSE `event:` name for this variant.
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::ThreadMessageDelta { .. } => "thread_message_delta",
            Self::DelegateStateChanged { .. } => "delegate_state_changed",
            Self::LocalReadingUpdated { .. } => "local_reading_updated",
            Self::Heartbeat { .. } => "heartbeat",
            Self::DaemonDraining { .. } => "daemon_draining",
            Self::HarnessPromptStarted { .. } => "harness_prompt_started",
            Self::HarnessPromptFinished { .. } => "harness_prompt_finished",
        }
    }

    /// Return a sanitized copy with credential fields stripped from snapshot payloads.
    pub fn sanitized(&self) -> Self {
        self.clone().into_sanitized()
    }

    pub(super) fn into_sanitized(self) -> Self {
        match self {
            Self::LocalReadingUpdated {
                snapshot,
                updated_at,
            } => Self::LocalReadingUpdated {
                snapshot: http::sanitize(&snapshot),
                updated_at,
            },
            Self::HarnessPromptStarted {
                request_id,
                target,
                model,
            } => Self::HarnessPromptStarted {
                request_id: harness_field(&request_id),
                target: harness_field(&target),
                model: harness_model_field(&model),
            },
            Self::HarnessPromptFinished {
                request_id,
                target,
                model,
                outcome,
                elapsed_ms,
                upstream_status,
                prompt_tokens,
                completion_tokens,
                total_tokens,
            } => Self::HarnessPromptFinished {
                request_id: harness_field(&request_id),
                target: harness_field(&target),
                model: harness_model_field(&model),
                outcome: harness_field(&outcome),
                elapsed_ms,
                upstream_status,
                prompt_tokens,
                completion_tokens,
                total_tokens,
            },
            Self::DaemonDraining { peers, .. } => Self::DaemonDraining {
                reason: "shutdown".into(),
                peers: peers.into_iter()
                    .filter(|p| p.starts_with("https://") && crate::pairing::valid_origin(p))
                    .take(8)
                    .collect(),
            },
            other => other,
        }
    }

    /// Build a [`LiveEvent::Heartbeat`] stamped with the current UTC time.
    pub fn heartbeat_now() -> Self {
        Self::Heartbeat {
            timestamp: Utc::now().to_rfc3339(),
        }
    }
}

/// A published [`LiveEvent`] assigned a bus-instance epoch and strictly increasing sequence ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SequencedEvent {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub published_at_ms: i64,
    pub epoch: String,
    pub id: u64,
    pub event: LiveEvent,
}

#[derive(Serialize)]
pub(super) struct WirePayload<'a> {
    #[serde(flatten)]
    event: &'a LiveEvent,
    transport: Value,
}

impl SequencedEvent {
    /// Wire `id:` value formatted as `<epoch>-<seq>`.
    pub fn wire_id(&self) -> String {
        format_event_id(&self.epoch, self.id)
    }

    /// Encode this event as a deterministic `text/event-stream` wire frame ending in `\n\n`.
    pub fn to_sse_frame(&self) -> String {
        let cursor = self.wire_id();
        let event = self.event.sanitized();
        let mut data = serde_json::to_string(&self.payload(&event, &cursor)).unwrap();
        if data.len() > MAX_EVENT_PAYLOAD_BYTES {
            let bounded = truncate_oversized_event(event, MAX_EVENT_PAYLOAD_BYTES);
            data = serde_json::to_string(&self.payload(&bounded, &cursor)).unwrap();
        }
        format_sse_frame(Some(&cursor), Some(self.event.event_name()), &data)
    }

    pub(super) fn payload<'a>(&self, event: &'a LiveEvent, cursor: &str) -> WirePayload<'a> {
        let correlation = match event {
            LiveEvent::ThreadMessageDelta { message_id, .. } => message_id,
            LiveEvent::DelegateStateChanged { task_id, .. } => task_id,
            LiveEvent::HarnessPromptStarted { request_id, .. }
            | LiveEvent::HarnessPromptFinished { request_id, .. } => request_id,
            _ => cursor,
        };
        WirePayload {
            event,
            transport: serde_json::json!({
                "domain": event.domain(), "revision": self.revision, "cursor": cursor,
                "origin": "fw-daemon",
                "correlation_id": truncate_utf8(correlation, MAX_CORRELATION_ID_BYTES),
                "freshness": {"published_at_ms": self.published_at_ms}
            }),
        }
    }
}

/// Format an SSE `id:` value from a bus epoch token and sequence number (`<epoch>-<seq>`).
pub fn format_event_id(epoch: &str, seq: u64) -> String {
    format!("{epoch}-{seq}")
}

/// Strip CR, LF, NUL, other control characters, and Unicode line/paragraph separators
/// so an SSE `id:`, `event:`, or comment field can never break out of a single line
/// or inject forged SSE fields.
pub fn sanitize_sse_field(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && c != '\u{2028}' && c != '\u{2029}')
        .collect()
}

/// Format a deterministic `text/event-stream` frame (`id:`, `event:`, `data:`, `\n\n`).
///
/// `id` and `event` are strictly sanitized via [`sanitize_sse_field`] to prevent CR/LF
/// or NUL injection. Multi-line `data` is split across `\r\n`, `\n`, and `\r` so every
/// payload line is prefixed with `data: `, making field injection via payload impossible.
pub fn format_sse_frame(id: Option<&str>, event: Option<&str>, data: &str) -> String {
    let mut out = String::new();
    if let Some(raw_id) = id {
        let clean = sanitize_sse_field(raw_id);
        if !clean.is_empty() {
            out.push_str("id: ");
            out.push_str(&clean);
            out.push('\n');
        }
    }
    if let Some(raw_event) = event {
        let clean = sanitize_sse_field(raw_event);
        if !clean.is_empty() {
            out.push_str("event: ");
            out.push_str(&clean);
            out.push('\n');
        }
    }
    let normalized = data.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.split('\n') {
        out.push_str("data: ");
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
    out
}

/// Format a sanitized SSE comment frame (`:<text>\n\n`).
pub fn format_sse_comment(comment: &str) -> String {
    let clean = sanitize_sse_field(comment);
    format!(":{clean}\n\n")
}

/// Encode a [`LiveEvent`] with an optional wire event ID into an SSE wire frame.
pub fn format_live_event_frame(id: Option<&str>, event: &LiveEvent) -> String {
    let json = serde_json::to_string(&event.sanitized()).expect("LiveEvent is serializable");
    format_sse_frame(id, Some(event.event_name()), &json)
}

/// Format a `stream_reset` control SSE frame informing a reconnecting client that
/// `Last-Event-ID` could not be seamlessly resumed and full state resync is required.
pub fn format_stream_reset_frame(reason: StreamResetReason) -> String {
    let payload = serde_json::json!({ "reason": reason.as_str() }).to_string();
    format_sse_frame(None, Some(STREAM_RESET_EVENT), &payload)
}

/// Format a terminal `lagged` SSE frame informing a slow consumer why the stream is closing.
pub fn format_lagged_frame() -> String {
    format_sse_frame(
        None,
        Some(LAGGED_EVENT),
        r#"{"reason":"subscriber_lagged"}"#,
    )
}

/// Parsed HTTP `Last-Event-ID` resume cursor.
///
/// Accepts both `<epoch>-<seq>` and legacy bare `<seq>` forms; legacy bare IDs carry
/// `epoch: None` so subscribers fail closed with a `stream_reset` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastEventId {
    pub epoch: Option<String>,
    pub seq: u64,
}

// A supplied but unreadable cursor must fail the epoch check, never start live-only.
pub(crate) fn request_cursor(raw: Option<&str>) -> Option<LastEventId> {
    raw.map(|value| parse_last_event_id(Some(value)).unwrap_or_else(|| LastEventId::legacy(0)))
}

impl LastEventId {
    /// Build a cursor for an explicit bus epoch and sequence number.
    pub fn with_epoch(epoch: impl Into<String>, seq: u64) -> Self {
        Self {
            epoch: Some(epoch.into()),
            seq,
        }
    }

    /// Build a legacy epoch-less cursor (always triggers fail-closed `stream_reset`).
    pub fn legacy(seq: u64) -> Self {
        Self { epoch: None, seq }
    }
}

/// Reason a reconnecting client cannot resume seamlessly from `Last-Event-ID`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamResetReason {
    /// `Last-Event-ID` was missing an epoch or carried an epoch from another bus instance.
    EpochMismatch,
    /// `Last-Event-ID` sequence number was ahead of the latest published event on this bus.
    SequenceAhead,
    /// One or more events in `last_seq + 1 ..= latest_seq` were already evicted (or replay is disabled).
    ReplayEvicted,
}

impl StreamResetReason {
    /// Stable wire `reason` string carried in the `stream_reset` JSON payload.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EpochMismatch => "epoch_mismatch",
            Self::SequenceAhead => "sequence_ahead",
            Self::ReplayEvicted => "replay_evicted",
        }
    }
}

/// Parse an HTTP `Last-Event-ID` header value into a [`LastEventId`] cursor.
///
/// Accepts `<epoch>-<seq>` (where `<epoch>` is non-empty ASCII alphanumeric and `<seq>` is an
/// unsigned `u64`) as well as legacy bare `<seq>`. Rejects empty strings, signs, control
/// characters, and malformed tokens, returning `None`.
pub fn parse_last_event_id(raw: Option<&str>) -> Option<LastEventId> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((epoch, seq_str)) = trimmed.split_once('-') {
        if epoch.is_empty()
            || !epoch.bytes().all(|b| b.is_ascii_alphanumeric())
            || seq_str.is_empty()
            || !seq_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let seq = seq_str.parse::<u64>().ok()?;
        return Some(LastEventId {
            epoch: Some(epoch.to_owned()),
            seq,
        });
    }
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seq = trimmed.parse::<u64>().ok()?;
    Some(LastEventId { epoch: None, seq })
}

#[cfg(debug_assertions)]
fn exceeds_payload_limit(event: &impl Serialize, limit: usize) -> bool {
    let mut counter = BoundedByteCounter { written: 0, limit };
    serde_json::to_writer(&mut counter, event).is_err()
}

/// Redact and bound a short harness event label (request id, target, model, outcome).
fn harness_field(value: &str) -> String {
    truncate_utf8(
        &fw_core::secrets::redact_string(value),
        TRUNCATED_FIELD_MAX_BYTES,
    )
}

/// Publish a harness model label only when it passes the strict model allowlist
/// ([`crate::harness_api::valid_harness_model`]) and does not look like a credential;
/// anything else becomes the fixed redaction marker.
fn harness_model_field(value: &str) -> String {
    if crate::harness_api::valid_harness_model(value)
        && fw_core::secrets::redact_string(value) == value
    {
        value.to_owned()
    } else {
        fw_core::secrets::REDACTED.to_owned()
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

pub(super) fn truncate_oversized_event(event: LiveEvent, max_bytes: usize) -> LiveEvent {
    let marker = format!("[truncated: payload exceeded {max_bytes} bytes]");
    let bounded = match event {
        LiveEvent::ThreadMessageDelta {
            thread_id,
            message_id,
            done,
            ..
        } => LiveEvent::ThreadMessageDelta {
            thread_id: truncate_utf8(&thread_id, TRUNCATED_FIELD_MAX_BYTES),
            message_id: truncate_utf8(&message_id, TRUNCATED_FIELD_MAX_BYTES),
            delta: marker,
            done,
        },
        LiveEvent::DelegateStateChanged { task_id, state, .. } => LiveEvent::DelegateStateChanged {
            task_id: truncate_utf8(&task_id, TRUNCATED_FIELD_MAX_BYTES),
            state: truncate_utf8(&state, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            summary: Some(marker),
        },
        LiveEvent::LocalReadingUpdated { updated_at, .. } => LiveEvent::LocalReadingUpdated {
            snapshot: serde_json::json!({
                "truncated": true,
                "reason": "payload_exceeded_limit",
                "max_bytes": max_bytes,
            }),
            updated_at: updated_at.map(|ts| truncate_utf8(&ts, TRUNCATED_SHORT_FIELD_MAX_BYTES)),
        },
        LiveEvent::DaemonDraining { .. } => LiveEvent::DaemonDraining {
            reason: "shutdown".into(),
            peers: Vec::new(),
        },
        LiveEvent::Heartbeat { timestamp } => LiveEvent::Heartbeat {
            timestamp: truncate_utf8(&timestamp, TRUNCATED_SHORT_FIELD_MAX_BYTES),
        },
        LiveEvent::HarnessPromptStarted {
            request_id,
            target,
            model,
        } => LiveEvent::HarnessPromptStarted {
            request_id: truncate_utf8(&request_id, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            target: truncate_utf8(&target, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            model: truncate_utf8(&model, TRUNCATED_SHORT_FIELD_MAX_BYTES),
        },
        LiveEvent::HarnessPromptFinished {
            request_id,
            target,
            model,
            outcome,
            elapsed_ms,
            upstream_status,
            prompt_tokens,
            completion_tokens,
            total_tokens,
        } => LiveEvent::HarnessPromptFinished {
            request_id: truncate_utf8(&request_id, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            target: truncate_utf8(&target, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            model: truncate_utf8(&model, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            outcome: truncate_utf8(&outcome, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            elapsed_ms,
            upstream_status,
            prompt_tokens,
            completion_tokens,
            total_tokens,
        },
    };
    #[cfg(debug_assertions)]
    debug_assert!(!exceeds_payload_limit(&bounded, max_bytes));
    bounded
}
