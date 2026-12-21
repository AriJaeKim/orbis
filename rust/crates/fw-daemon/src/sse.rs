//! Bounded Server-Sent Events (SSE) event bus and loopback streaming endpoint.
//!
//! Models typed daemon live events ([`LiveEvent`]), deterministic `text/event-stream`
//! wire framing with strict CR/LF injection sanitization, bounded `Last-Event-ID`
//! ring-buffer replay for reconnecting clients, and bounded per-subscriber queues
//! that cleanly disconnect slow consumers instead of growing RAM unboundedly.
//!
//! Subscribe before fetching a snapshot. Discard events through its cursor and
//! apply later IDs once, in order. Sequenced payloads include transport metadata
//! with per-domain revisions and publication time. On resnapshot_required,
//! invalidate the old baseline and repeat the snapshot handshake. The oldest
//! available cursor names the first retained event, or null for an empty ring.
#![forbid(unsafe_code)]

use crate::http::{self, BearerToken, Response};
use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    io::{self, Write},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Canonical route for the bearer-authenticated SSE event stream.
pub const SSE_STREAM_PATH: &str = "/v1/events/stream";
/// Default number of recent sequenced events retained for `Last-Event-ID` replay.
/// Gaps beyond this window require a fresh snapshot.
pub const DEFAULT_REPLAY_CAPACITY: usize = 32;
/// The changed-key index is advisory and cannot prove continuity of incremental events.
pub const SSE_DELTA_KEY_RING_CAPACITY: usize = 50;
/// Default maximum number of unread live events buffered per subscriber before eviction.
pub const DEFAULT_SUBSCRIBER_QUEUE_CAPACITY: usize = 64;
/// Default hard cap on concurrent active SSE subscribers.
pub const DEFAULT_MAX_SUBSCRIBERS: usize = 64;
/// Default idle duration (seconds) before emitting an unsequenced SSE keepalive heartbeat.
pub const SSE_HEARTBEAT_IDLE_SECS: u64 = crate::http_guards::HEARTBEAT_INTERVAL.as_secs();
/// Default idle heartbeat cadence for open SSE connections.
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS);
/// Default socket write timeout in seconds applied to SSE streams so wedged TCP peers disconnect.
const DEFAULT_WRITE_TIMEOUT_SECS: u64 = 2;
/// Default socket write timeout applied to SSE streams so wedged TCP peers disconnect.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(DEFAULT_WRITE_TIMEOUT_SECS);
/// Shutdown poll slice in milliseconds used when automatic idle heartbeats are disabled.
const SHUTDOWN_POLL_INTERVAL_MS: u64 = 250;
/// Hard per-event serialized JSON byte cap enforced before retaining or broadcasting.
pub const MAX_EVENT_PAYLOAD_BYTES: usize = 16 * 1024;
/// Control SSE `event:` name emitted when `Last-Event-ID` cannot be seamlessly resumed.
pub const STREAM_RESET_EVENT: &str = "stream_reset";
/// Recovery metadata for a missing cursor or slow reader.
pub const RESNAPSHOT_REQUIRED_EVENT: &str = "resnapshot_required";
pub const LAGGED_EVENT: &str = "lagged";

const MAX_CORRELATION_ID_BYTES: usize = 128;
const TRUNCATED_FIELD_MAX_BYTES: usize = 128;
const TRUNCATED_SHORT_FIELD_MAX_BYTES: usize = 64;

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

/// A validated daemon status snapshot retained for display during recovery.
#[derive(Debug)]
pub struct RecoveredStatus {
    pub snapshot: Value,
    pub stale: bool,
    updated_at: DateTime<FixedOffset>,
}

/// Consumer-side state for a decoded SSE stream and its status fallback.
///
/// The caller dispatches the requested GET using the stream's bearer token and
/// reports its completion once, including transport failure or cancellation.
#[derive(Debug, Default)]
pub struct SseStatusRecovery {
    reading: Option<RecoveredStatus>,
    fetch_pending: bool,
    pending_marker_at: Option<DateTime<FixedOffset>>,
}

impl SseStatusRecovery {
    pub fn reading(&self) -> Option<&RecoveredStatus> {
        self.reading.as_ref()
    }

    /// Returns the path for an authenticated unconditional GET when a new fetch is needed.
    pub fn on_event(&mut self, event: LiveEvent) -> Option<&'static str> {
        let LiveEvent::LocalReadingUpdated {
            snapshot,
            updated_at,
        } = event
        else {
            return None;
        };

        if is_truncated_status(&snapshot) {
            if let Some(marker_at) = Self::parse_timestamp(&snapshot, updated_at.as_deref())
                && self
                    .pending_marker_at
                    .is_none_or(|current| marker_at > current)
            {
                self.pending_marker_at = Some(marker_at);
            }
            if self.fetch_pending {
                return None;
            }
            self.fetch_pending = true;
            return Some("/v1/status");
        }

        if let Some(reading) = Self::validate(snapshot, updated_at.as_deref()) {
            self.apply(reading);
        }
        None
    }

    /// Completes the pending unconditional GET. Pass `None` on transport failure.
    ///
    /// Returns `Some("/v1/status")` when a newer truncation marker arrived while
    /// the fetch was in flight and the fetched snapshot is still older than it.
    pub fn finish_fetch(&mut self, response: Option<&Response>) -> Option<&'static str> {
        if !std::mem::take(&mut self.fetch_pending) {
            return None;
        }
        let pending_marker_at = self.pending_marker_at.take();
        let fetched = response
            .filter(|response| response.status == 200)
            .and_then(|response| serde_json::from_slice::<Value>(&response.body).ok())
            .filter(|body| body["schema_version"].as_u64() == Some(u64::from(http::SCHEMA_VERSION)))
            .and_then(|mut body| Self::validate(body["status"].take(), None));

        if let Some(reading) = fetched {
            self.apply(reading);
            if let Some(marker_at) = pending_marker_at {
                let behind_marker = self
                    .reading
                    .as_ref()
                    .is_none_or(|current| current.updated_at < marker_at);
                if behind_marker {
                    if let Some(current) = &mut self.reading {
                        current.stale = true;
                    }
                    self.fetch_pending = true;
                    self.pending_marker_at = Some(marker_at);
                    return Some("/v1/status");
                }
            }
        } else if let Some(reading) = &mut self.reading {
            reading.stale = true;
        }
        None
    }

    fn parse_timestamp(snapshot: &Value, event_timestamp: Option<&str>) -> Option<DateTime<FixedOffset>> {
        let timestamp = snapshot["updated_at"].as_str().or(event_timestamp)?;
        DateTime::parse_from_rfc3339(timestamp).ok()
    }

    fn validate(snapshot: Value, event_timestamp: Option<&str>) -> Option<RecoveredStatus> {
        if !snapshot.is_object() || is_truncated_status(&snapshot) {
            return None;
        }
        let updated_at = Self::parse_timestamp(&snapshot, event_timestamp)?;
        Some(RecoveredStatus {
            snapshot,
            stale: false,
            updated_at,
        })
    }

    fn apply(&mut self, reading: RecoveredStatus) {
        if self
            .reading
            .as_ref()
            .is_none_or(|current| reading.updated_at >= current.updated_at)
        {
            self.reading = Some(reading);
        }
    }
}

fn is_truncated_status(snapshot: &Value) -> bool {
    snapshot["truncated"].as_bool() == Some(true)
}

#[cfg(test)]
mod status_recovery_tests {
    use super::*;
    use serde_json::json;

    const FIRST: &str = "2026-12-07T06:30:00-08:00";
    const SECOND: &str = "2026-12-07T14:30:01Z";
    const THIRD: &str = "2026-12-07T14:30:01.500Z";

    fn status(updated_at: &str, weekly_pct: u8) -> Value {
        json!({"updated_at": updated_at, "weekly_pct": weekly_pct})
    }

    fn inline(snapshot: Value) -> LiveEvent {
        LiveEvent::LocalReadingUpdated {
            updated_at: snapshot["updated_at"].as_str().map(str::to_owned),
            snapshot,
        }
    }

    fn response(snapshot: &Value) -> Response {
        Response {
            status: 200,
            headers: Vec::new(),
            body: serde_json::to_vec(&json!({
                "schema_version": http::SCHEMA_VERSION,
                "status": snapshot,
            }))
            .unwrap(),
        }
    }

    fn oversized_status_at(updated_at: &str, weekly_pct: u8) -> (Value, LiveEvent) {
        let mut full = status(updated_at, weekly_pct);
        full["details"] = json!("a".repeat(MAX_EVENT_PAYLOAD_BYTES));
        let marker = EventBus::new().publish(inline(full.clone()));
        (full, marker.event)
    }

    fn oversized_status() -> (Value, LiveEvent) {
        oversized_status_at(SECOND, 12)
    }

    #[test]
    fn ten_markers_share_one_fetch_and_never_replace_visible_status() {
        let mut recovery = SseStatusRecovery::default();
        let previous = status(FIRST, 11);
        recovery.on_event(inline(previous.clone()));
        let (full, marker) = oversized_status();
        assert_eq!(recovery.on_event(marker.clone()), Some("/v1/status"));
        for _ in 0..10 {
            assert_eq!(recovery.on_event(marker.clone()), None);
            assert_eq!(recovery.reading().unwrap().snapshot, previous);
        }
        recovery.finish_fetch(Some(&response(&full)));
        let reading = recovery.reading().unwrap();
        assert_eq!(reading.snapshot, full);
        assert!(!reading.stale);
    }

    #[test]
    fn newer_inline_status_survives_late_fetch() {
        let mut recovery = SseStatusRecovery::default();
        let (full, marker) = oversized_status();
        assert_eq!(recovery.on_event(marker), Some("/v1/status"));
        let newer = status(THIRD, 13);
        recovery.on_event(inline(newer.clone()));
        recovery.finish_fetch(Some(&response(&full)));
        assert_eq!(recovery.reading().unwrap().snapshot, newer);
        assert!(!recovery.reading().unwrap().stale);
    }

    #[test]
    fn newer_marker_during_inflight_fetch_marks_stale_and_requests_refetch() {
        let mut recovery = SseStatusRecovery::default();
        let (snap_a, marker_a) = oversized_status_at(SECOND, 12);
        let (snap_b, marker_b) = oversized_status_at(THIRD, 14);

        assert_eq!(recovery.on_event(marker_a), Some("/v1/status"));
        assert_eq!(recovery.on_event(marker_b), None);

        assert_eq!(
            recovery.finish_fetch(Some(&response(&snap_a))),
            Some("/v1/status")
        );
        let reading = recovery.reading().unwrap();
        assert_eq!(reading.snapshot, snap_a);
        assert!(reading.stale);

        assert_eq!(recovery.finish_fetch(Some(&response(&snap_b))), None);
        let reading = recovery.reading().unwrap();
        assert_eq!(reading.snapshot, snap_b);
        assert!(!reading.stale);
    }

    #[test]
    fn failed_fetch_retains_status_and_allows_retry() {
        let mut recovery = SseStatusRecovery::default();
        let prior = status(FIRST, 11);
        recovery.on_event(inline(prior.clone()));
        let (full, marker) = oversized_status();
        assert_eq!(recovery.on_event(marker.clone()), Some("/v1/status"));
        recovery.finish_fetch(None);
        let reading = recovery.reading().unwrap();
        assert_eq!(reading.snapshot, prior);
        assert!(reading.stale);
        assert_eq!(recovery.on_event(marker), Some("/v1/status"));
        recovery.finish_fetch(Some(&response(&full)));
        assert_eq!(recovery.reading().unwrap().snapshot, full);
        assert!(!recovery.reading().unwrap().stale);
    }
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

    fn domain(&self) -> &'static str {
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

    fn into_sanitized(self) -> Self {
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
struct WirePayload<'a> {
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

    fn payload<'a>(&self, event: &'a LiveEvent, cursor: &str) -> WirePayload<'a> {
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

/// Bounds controlling memory and concurrency of an [`EventBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusConfig {
    /// Maximum number of recent events retained for `Last-Event-ID` replay (`0` disables replay).
    pub replay_capacity: usize,
    /// Maximum unread live events queued per subscriber before clean eviction (must be >= 1).
    pub subscriber_queue_capacity: usize,
    /// Hard cap on simultaneous active subscribers (must be >= 1).
    pub max_subscribers: usize,
}

impl Default for BusConfig {
    fn default() -> Self {
        Self {
            replay_capacity: DEFAULT_REPLAY_CAPACITY,
            subscriber_queue_capacity: DEFAULT_SUBSCRIBER_QUEUE_CAPACITY,
            max_subscribers: DEFAULT_MAX_SUBSCRIBERS,
        }
    }
}

/// Why [`EventBus::subscribe`] refused a new subscriber.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscribeError {
    /// Active subscriber count reached [`BusConfig::max_subscribers`].
    TooManySubscribers,
    /// The event bus has been closed.
    BusClosed,
}

impl fmt::Display for SubscribeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManySubscribers => f.write_str("maximum SSE subscriber limit reached"),
            Self::BusClosed => f.write_str("SSE event bus is closed"),
        }
    }
}

impl std::error::Error for SubscribeError {}

/// Why [`EventBus::try_publish`] refused an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishError {
    /// Serialized JSON representation exceeded [`MAX_EVENT_PAYLOAD_BYTES`].
    PayloadTooLarge { max_bytes: usize },
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { max_bytes } => {
                write!(f, "SSE event payload exceeds {max_bytes}-byte limit")
            }
        }
    }
}

impl std::error::Error for PublishError {}

struct BoundedByteCounter {
    written: usize,
    limit: usize,
}

impl Write for BoundedByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written = self.written.saturating_add(buf.len());
        if self.written > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "event payload exceeded byte limit",
            ));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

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

fn truncate_oversized_event(event: LiveEvent, max_bytes: usize) -> LiveEvent {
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
    debug_assert!(!exceeds_payload_limit(&bounded, max_bytes));
    bounded
}

/// Outcome of polling or waiting on an [`EventSubscription`].
#[derive(Debug, Clone, PartialEq)]
pub enum RecvOutcome {
    /// Next sequenced event (replayed or live).
    Event(Box<SequencedEvent>),
    /// Wait deadline elapsed without a new event.
    Timeout,
    /// Subscriber fell behind its bounded queue and was cleanly evicted.
    Lagged,
    /// Event bus closed (or caller shutdown flag was raised).
    Closed,
}

// Preserve the owned public receive API. Live writers and replay cursors
// share one immutable payload and one lazily encoded frame outside the bus lock.
struct Broadcast {
    event: SequencedEvent,
    frame: std::sync::OnceLock<String>,
}

impl Broadcast {
    fn frame(&self) -> &str {
        self.frame.get_or_init(|| self.event.to_sse_frame())
    }
}

enum Delivery {
    Event(Arc<Broadcast>),
    Timeout,
    Closed,
    Lagged,
}

use crate::live_stream_coalescer::{DEFAULT_MAX_BYTES, EntityFamily, LiveStreamCoalescer};

struct SubscriberQueue {
    queue: LiveStreamCoalescer<(), Arc<Broadcast>>,
    last_reading: Option<DateTime<FixedOffset>>,
    closed: bool,
    lagged: bool,
}

struct SubscriberInner {
    state: Mutex<SubscriberQueue>,
    condvar: Condvar,
}

impl SubscriberInner {
    fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(SubscriberQueue {
                queue: LiveStreamCoalescer::new(capacity, DEFAULT_MAX_BYTES),
                last_reading: None,
                closed: false,
                lagged: false,
            }),
            condvar: Condvar::new(),
        }
    }
}

struct BusState {
    next_id: u64,
    revisions: HashMap<&'static str, u64>,
    next_sub_id: u64,
    closed: bool,
    replay: VecDeque<Arc<Broadcast>>,
    delta_keys: HashMap<DeltaKey, u64>,
    delta_evicted_through_seq: u64,
    subscribers: HashMap<u64, Arc<SubscriberInner>>,
}

fn record_delta_key(state: &mut BusState, key: DeltaKey, seq: u64, capacity: usize) {
    if capacity == 0 {
        state.delta_evicted_through_seq = state.delta_evicted_through_seq.max(seq);
        return;
    }
    if let Some(existing) = state.delta_keys.get_mut(&key) {
        *existing = seq;
        return;
    }
    if state.delta_keys.len() >= capacity
        && let Some((oldest_key, oldest_seq)) = state
            .delta_keys
            .iter()
            .min_by_key(|&(_, &last_seq)| last_seq)
            .map(|(k, &s)| (k.clone(), s))
    {
        state.delta_keys.remove(&oldest_key);
        state.delta_evicted_through_seq = state.delta_evicted_through_seq.max(oldest_seq);
    }
    state.delta_keys.insert(key, seq);
}

static NEXT_EPOCH_COUNTER: AtomicU64 = AtomicU64::new(1);

fn generate_bus_epoch() -> String {
    let seq = NEXT_EPOCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 8];
    let rand_u64 = if getrandom::fill(&mut bytes).is_ok() {
        u64::from_be_bytes(bytes)
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    };
    let mixed = rand_u64 ^ seq.rotate_left(32);
    format!("{mixed:016x}")
}

struct BusInner {
    epoch: String,
    config: BusConfig,
    state: Mutex<BusState>,
}

/// Thread-safe, bounded broadcast bus for daemon SSE events.
///
/// Lock order is strictly `BusInner::state` -> `SubscriberInner::state`, preventing
/// deadlocks between publishers, subscribers, and drop cleanup.
#[derive(Clone)]
pub struct EventBus {
    inner: Arc<BusInner>,
}

impl fmt::Debug for EventBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("EventBus")
            .field("epoch", &self.inner.epoch)
            .field("config", &self.inner.config)
            .field("latest_id", &state.next_id)
            .field("replay_len", &state.replay.len())
            .field("delta_key_len", &state.delta_keys.len())
            .field("subscriber_count", &state.subscribers.len())
            .field("closed", &state.closed)
            .finish()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    /// Create a bus with [`BusConfig::default`].
    pub fn new() -> Self {
        Self::with_config(BusConfig::default()).expect("default BusConfig is valid")
    }

    /// Create a bus with explicit bounds. Fails if `subscriber_queue_capacity == 0`
    /// or `max_subscribers == 0`.
    pub fn with_config(config: BusConfig) -> io::Result<Self> {
        if config.subscriber_queue_capacity == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "subscriber_queue_capacity must be at least 1",
            ));
        }
        if config.max_subscribers == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "max_subscribers must be at least 1",
            ));
        }
        Ok(Self {
            inner: Arc::new(BusInner {
                epoch: generate_bus_epoch(),
                config,
                state: Mutex::new(BusState {
                    next_id: 0,
                    revisions: HashMap::new(),
                    next_sub_id: 0,
                    closed: false,
                    replay: VecDeque::with_capacity(
                        config.replay_capacity.min(DEFAULT_REPLAY_CAPACITY),
                    ),
                    delta_keys: HashMap::with_capacity(SSE_DELTA_KEY_RING_CAPACITY),
                    delta_evicted_through_seq: 0,
                    subscribers: HashMap::new(),
                }),
            }),
        })
    }

    /// Unique per-bus-instance epoch token embedded in SSE event IDs (`<epoch>-<seq>`).
    pub fn epoch(&self) -> &str {
        &self.inner.epoch
    }

    /// Bounds configured on this bus.
    pub fn config(&self) -> BusConfig {
        self.inner.config
    }

    /// Publish a sanitized event, rejecting payloads whose serialized JSON exceeds
    /// [`MAX_EVENT_PAYLOAD_BYTES`] before entering the replay ring or subscriber queues.
    pub fn try_publish(&self, event: LiveEvent) -> Result<SequencedEvent, PublishError> {
        self.publish_checked(event.into_sanitized(), false)
    }

    /// Publish a sanitized event to the replay ring buffer and all live subscribers.
    ///
    /// Payloads whose serialized JSON exceeds [`MAX_EVENT_PAYLOAD_BYTES`] are replaced
    /// with a compact bounded truncation marker of the same variant before storing in the
    /// replay ring or broadcasting to subscribers, guaranteeing bounded memory usage.
    ///
    /// Subscribers whose bounded queue is already full are marked lagged, cleared to
    /// bound RAM, notified to disconnect cleanly, and removed from the bus.
    pub fn publish(&self, event: LiveEvent) -> SequencedEvent {
        self.publish_checked(event.into_sanitized(), true)
            .expect("oversized events are truncated")
    }

    fn publish_checked(
        &self,
        event: LiveEvent,
        truncate: bool,
    ) -> Result<SequencedEvent, PublishError> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let domain = event.domain();
        let mut sequenced = SequencedEvent {
            revision: state.revisions.get(domain).copied().unwrap_or(0).saturating_add(1),
            published_at_ms: Utc::now().timestamp_millis(),
            epoch: self.inner.epoch.clone(),
            id: state.next_id.saturating_add(1),
            event,
        };
        let cursor = sequenced.wire_id();
        let payload = sequenced.payload(&sequenced.event, &cursor);
        let mut counter = BoundedByteCounter { written: 0, limit: MAX_EVENT_PAYLOAD_BYTES };
        if serde_json::to_writer(&mut counter, &payload).is_err() {
            if !truncate {
                return Err(PublishError::PayloadTooLarge {
                    max_bytes: MAX_EVENT_PAYLOAD_BYTES,
                });
            }
            sequenced.event = truncate_oversized_event(sequenced.event, MAX_EVENT_PAYLOAD_BYTES);
            counter.written = 0;
            serde_json::to_writer(&mut counter, &sequenced.payload(&sequenced.event, &cursor))
                .map_err(|_| PublishError::PayloadTooLarge { max_bytes: MAX_EVENT_PAYLOAD_BYTES })?;
        }
        // JSON is a single line. Keep frame encoding lazy outside the bus lock.
        let wire_bytes = counter.written
            + "id: \nevent: \ndata: \n\n".len() + cursor.len() + sequenced.event.event_name().len();
        let broadcast = Arc::new(Broadcast {
            event: sequenced.clone(),
            frame: Default::default(),
        });
        state.next_id = sequenced.id;
        state.revisions.insert(domain, sequenced.revision);
        if self.inner.config.replay_capacity > 0 {
            if state.replay.len() >= self.inner.config.replay_capacity {
                state.replay.pop_front();
            }
            state.replay.push_back(Arc::clone(&broadcast));
        }
        if let Some(key) = sequenced.event.delta_key() {
            record_delta_key(&mut state, key, sequenced.id, SSE_DELTA_KEY_RING_CAPACITY);
        }
        let reading = match &sequenced.event {
            LiveEvent::LocalReadingUpdated { snapshot, updated_at }
                if snapshot.is_object() && !is_truncated_status(snapshot) =>
                SseStatusRecovery::parse_timestamp(snapshot, updated_at.as_deref()),
            _ => None,
        };
        let mut evict = Vec::new();
        for (&sub_id, sub) in &state.subscribers {
            let mut q = sub.state.lock().unwrap_or_else(|e| e.into_inner());
            if q.closed {
                evict.push(sub_id);
                continue;
            }
            // A stale reading must never replace a fresher pending snapshot.
            let key = reading.filter(|at| q.last_reading.is_none_or(|last| *at >= last))
                .map(|_| (EntityFamily::LocalReading, ()));
            q.last_reading = reading;
            if q.queue.offer(sequenced.id, key, wire_bytes, Arc::clone(&broadcast)).is_err() {
                // Slow consumer: free queued events immediately and trigger clean disconnect.
                q.queue.clear_pending();
                q.lagged = true;
                q.closed = true;
                sub.condvar.notify_all();
                evict.push(sub_id);
            } else {
                sub.condvar.notify_one();
            }
        }
        for sub_id in evict {
            state.subscribers.remove(&sub_id);
        }
        Ok(sequenced)
    }

    /// Register a new bounded subscriber, atomically capturing any missed replay events
    /// with `id > last_event_id.seq` when the cursor epoch matches this bus.
    ///
    /// Fails closed whenever `last_event_id` is supplied and either its epoch does not match
    /// [`EventBus::epoch`], its sequence number is ahead of [`EventBus::latest_id`], or the
    /// replay ring does not cover `last_seq + 1 ..= latest_id` (including when the ring is
    /// empty or `replay_capacity == 0`). In those cases `replay_truncated()` is `true` and
    /// `stream_reset_reason()` is populated so [`stream_to_writer`] emits a leading
    /// `event: stream_reset` frame before streaming replayed/live events.
    pub fn subscribe(
        &self,
        last_event_id: Option<LastEventId>,
    ) -> Result<EventSubscription, SubscribeError> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(SubscribeError::BusClosed);
        }
        if state.subscribers.len() >= self.inner.config.max_subscribers {
            return Err(SubscribeError::TooManySubscribers);
        }

        let mut replay_backlog = VecDeque::new();
        let mut replay_truncated = false;
        let mut stream_reset_reason = None;
        if let Some(cursor) = last_event_id {
            if cursor.epoch.as_deref() != Some(self.inner.epoch.as_str()) {
                replay_truncated = true;
                stream_reset_reason = Some(StreamResetReason::EpochMismatch);
            } else if cursor.seq > state.next_id {
                replay_truncated = true;
                stream_reset_reason = Some(StreamResetReason::SequenceAhead);
            } else if cursor.seq < state.next_id {
                let first_needed = cursor.seq.saturating_add(1);
                let ring_covers = state
                    .replay
                    .front()
                    .is_some_and(|oldest| oldest.event.id <= first_needed);
                if !ring_covers {
                    replay_truncated = true;
                    stream_reset_reason = Some(StreamResetReason::ReplayEvicted);
                }
                replay_backlog.extend(
                    state
                        .replay
                        .iter()
                        .filter(|ev| ev.event.id > cursor.seq)
                        .cloned(),
                );
            }
        }

        state.next_sub_id = state.next_sub_id.saturating_add(1);
        let sub_id = state.next_sub_id;
        let sub_inner = Arc::new(SubscriberInner::new(
            self.inner.config.subscriber_queue_capacity,
        ));
        state.subscribers.insert(sub_id, Arc::clone(&sub_inner));

        Ok(EventSubscription {
            bus: self.clone(),
            sub_id,
            inner: sub_inner,
            replay_backlog,
            replay_truncated,
            stream_reset_reason,
            reset_frame_emitted: false,
            session: None,
        })
    }

    /// Snapshot all retained events with `id > last_event_id` without registering a subscriber.
    pub fn replay_since(&self, last_event_id: u64) -> Vec<SequencedEvent> {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .replay
            .iter()
            .filter(|ev| ev.event.id > last_event_id)
            .map(|ev| ev.event.clone())
            .collect()
    }

    /// Sequence ID of the most recently published event, or `0` if none published yet.
    pub fn latest_id(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .next_id
    }

    /// Current number of active registered subscribers.
    pub fn subscriber_count(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .subscribers
            .len()
    }

    /// Current number of events stored in the replay ring buffer.
    pub fn replay_len(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay
            .len()
    }

    /// Current number of distinct entity keys tracked in the bounded delta resume map.
    pub fn delta_key_len(&self) -> usize {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .delta_keys
            .len()
    }

    /// Return all `(key, latest_seq)` pairs changed after `last_event_id` in ascending sequence
    /// order, or `None` if `last_event_id` predates keys evicted from the 50-key delta ring.
    pub fn delta_keys_since(&self, last_event_id: u64) -> Option<Vec<(DeltaKey, u64)>> {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if last_event_id < state.delta_evicted_through_seq {
            return None;
        }
        let mut entries: Vec<(DeltaKey, u64)> = state
            .delta_keys
            .iter()
            .filter(|&(_, &seq)| seq > last_event_id)
            .map(|(k, &seq)| (k.clone(), seq))
            .collect();
        entries.sort_unstable_by_key(|(_, seq)| *seq);
        Some(entries)
    }

    /// Close the bus, waking and disconnecting all active subscribers.
    pub fn close(&self) {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        for (_, sub) in state.subscribers.drain() {
            let mut q = sub.state.lock().unwrap_or_else(|e| e.into_inner());
            q.closed = true;
            sub.condvar.notify_all();
        }
    }

    /// True after [`EventBus::close`] has been called.
    pub fn is_closed(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    /// Wake all waiting subscribers without closing the bus (used when a listener shuts down).
    ///
    /// Holds each subscriber's state mutex around `notify_all()` so a thread that observed
    /// `shutdown == false` cannot miss the wakeup before entering `wait_timeout`.
    pub(crate) fn notify_all(&self) {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        for sub in state.subscribers.values() {
            let _q = sub.state.lock().unwrap_or_else(|e| e.into_inner());
            sub.condvar.notify_all();
        }
    }
}

/// Handle to one active bounded SSE subscription. Unregisters automatically on drop.
pub struct EventSubscription {
    bus: EventBus,
    sub_id: u64,
    inner: Arc<SubscriberInner>,
    replay_backlog: VecDeque<Arc<Broadcast>>,
    replay_truncated: bool,
    stream_reset_reason: Option<StreamResetReason>,
    reset_frame_emitted: bool,
    pub(crate) session: Option<crate::auth_store::StreamSession>,
}

#[derive(Serialize)]
struct ResnapshotRequired {
    reason: &'static str,
    oldest_available_cursor: Option<String>,
    current_cursor: String,
}

impl EventSubscription {
    fn recovery_frame(&self, reason: &'static str) -> String {
        let state = self.bus.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let recovery = ResnapshotRequired {
            reason,
            oldest_available_cursor: state.replay.front().map(|ev| ev.event.wire_id()),
            current_cursor: format_event_id(self.bus.epoch(), state.next_id),
        };
        drop(state);
        let data = serde_json::to_string(&recovery).expect("serializable recovery");
        format_sse_frame(None, Some(RESNAPSHOT_REQUIRED_EVENT), &data)
    }

    /// True when the requested `Last-Event-ID` could not be seamlessly resumed (epoch
    /// mismatch/missing, future sequence ID, or evicted/disabled replay ring).
    pub fn replay_truncated(&self) -> bool {
        self.replay_truncated
    }

    /// Reason a `stream_reset` control frame is required for this subscription, if any.
    pub fn stream_reset_reason(&self) -> Option<StreamResetReason> {
        self.stream_reset_reason
    }

    fn take_pending_reset_reason(&mut self) -> Option<StreamResetReason> {
        if self.reset_frame_emitted {
            return None;
        }
        self.reset_frame_emitted = true;
        self.stream_reset_reason
    }

    /// Non-blocking poll for the next event or terminal state.
    pub fn try_recv(&mut self) -> Option<RecvOutcome> {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.lagged {
            self.replay_backlog.clear();
            return Some(RecvOutcome::Lagged);
        }
        if let Some(ev) = self.replay_backlog.pop_front() {
            return Some(RecvOutcome::Event(Box::new(ev.event.clone())));
        }
        if let Some(ev) = state.queue.pop_front() {
            return Some(RecvOutcome::Event(Box::new(ev.event.clone())));
        }
        if state.closed {
            return Some(RecvOutcome::Closed);
        }
        None
    }

    /// Wait up to `timeout` for the next event, lag eviction, or bus close.
    pub fn recv_timeout(&mut self, timeout: Duration) -> RecvOutcome {
        self.recv_timeout_until(timeout, None)
    }

    /// Wait up to `timeout` for the next event, returning early with [`RecvOutcome::Closed`]
    /// if `shutdown` is set.
    pub fn recv_timeout_until(
        &mut self,
        timeout: Duration,
        shutdown: Option<&AtomicBool>,
    ) -> RecvOutcome {
        match self.next_delivery(timeout, shutdown) {
            Delivery::Event(ev) => RecvOutcome::Event(Box::new(ev.event.clone())),
            Delivery::Timeout => RecvOutcome::Timeout,
            Delivery::Lagged => RecvOutcome::Lagged,
            Delivery::Closed => RecvOutcome::Closed,
        }
    }

    fn next_delivery(&mut self, timeout: Duration, shutdown: Option<&AtomicBool>) -> Delivery {
        if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Delivery::Closed;
        }
        let deadline = Instant::now() + timeout;
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Delivery::Closed;
            }
            if state.lagged {
                self.replay_backlog.clear();
                return Delivery::Lagged;
            }
            if let Some(ev) = self.replay_backlog.pop_front() {
                return Delivery::Event(ev);
            }
            if let Some(ev) = state.queue.pop_front() {
                return Delivery::Event(ev);
            }
            if state.closed {
                return Delivery::Closed;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Delivery::Timeout;
            }
            let (next_state, _) = self
                .inner
                .condvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner());
            state = next_state;
        }
    }
}

impl Drop for EventSubscription {
    fn drop(&mut self) {
        {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.queue.clear_pending();
            self.inner.condvar.notify_all();
        }
        let mut bus_state = self
            .bus
            .inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        bus_state.subscribers.remove(&self.sub_id);
    }
}

/// Configuration for streaming an [`EventSubscription`] over an HTTP response connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamConfig {
    /// Emit an unsequenced `heartbeat` keep-alive event after this much idle time.
    /// `None` disables automatic idle heartbeats.
    pub heartbeat_interval: Option<Duration>,
    /// Per-write timeout on the TCP stream so wedged peers disconnect cleanly.
    pub write_timeout: Duration,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval: Some(DEFAULT_HEARTBEAT_INTERVAL),
            write_timeout: DEFAULT_WRITE_TIMEOUT,
        }
    }
}

/// Reason an SSE stream loop terminated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamExit {
    /// Subscriber fell behind its bounded queue and was evicted.
    Lagged,
    /// Backing [`EventBus`] was closed.
    BusClosed,
    /// Shutdown signal was raised by the owning server.
    Shutdown,
    /// Browser session expired, was revoked, or could no longer be verified.
    SessionEnded,
    /// Socket write or flush failed (client disconnected or timed out).
    IoError,
}

/// Result of authenticating and validating a raw HTTP request targeting `/v1/events/stream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamRequestOutcome {
    /// Authorized `GET /v1/events/stream` ready to upgrade into an SSE stream.
    Stream { last_event_id: Option<LastEventId> },
    /// Authorized `HEAD /v1/events/stream` answered with SSE headers and empty body.
    Head(Response),
    /// Rejected request (400, 401, 404, 405, 413, 431, or 505).
    Reject(Response),
}

/// Standard HTTP response headers for `GET /v1/events/stream`.
pub fn sse_response_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Content-Type", "text/event-stream".into()),
        ("Cache-Control", "no-cache".into()),
        ("X-Accel-Buffering", "no".into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
    ]
}

/// HTTP `200 OK` handshake response carrying the SSE stream headers and an empty body.
pub fn sse_handshake_response() -> Response {
    Response {
        status: 200,
        headers: sse_response_headers(),
        body: Vec::new(),
    }
}

/// Pure, socket-free validator for `GET /v1/events/stream` requests.
///
/// Enforces the same HTTP/1.1 framing, loopback `Host` guard, and constant-time bearer
/// authentication as [`crate::http::route_with_auth`].
pub fn authorize_stream_request(raw: &[u8], token: Option<&BearerToken>) -> StreamRequestOutcome {
    let head = match http::parse(raw) {
        Ok(h) => h,
        Err(resp) => return StreamRequestOutcome::Reject(resp),
    };
    if head.path != SSE_STREAM_PATH {
        return StreamRequestOutcome::Reject(http::error(404, "not_found"));
    }
    if let Some(token) = token
        && !token.authorizes(head.authorization)
    {
        return StreamRequestOutcome::Reject(http::error(401, "unauthorized"));
    }
    match head.method {
        "GET" => StreamRequestOutcome::Stream {
            last_event_id: request_cursor(head.last_event_id),
        },
        "HEAD" => StreamRequestOutcome::Head(sse_handshake_response()),
        _ => StreamRequestOutcome::Reject(http::error(405, "method_not_allowed")),
    }
}

/// Return whether an SSE stream has been idle for at least its configured heartbeat window.
///
/// Always returns `false` when `idle_window` is `None` or when a real event or previous
/// heartbeat was written more recently than `idle_window`.
pub fn should_emit_idle_heartbeat(
    last_activity: Instant,
    now: Instant,
    idle_window: Option<Duration>,
) -> bool {
    let Some(window) = idle_window else {
        return false;
    };
    now.saturating_duration_since(last_activity) >= window
}

fn next_stream_wait(
    last_activity: Instant,
    now: Instant,
    idle_window: Option<Duration>,
) -> Duration {
    match idle_window {
        Some(window) => window.saturating_sub(now.saturating_duration_since(last_activity)),
        None => Duration::from_millis(SHUTDOWN_POLL_INTERVAL_MS),
    }
}

/// Write the `200 OK` SSE handshake followed by replayed, live, and idle heartbeat frames
/// until the client disconnects, lags behind backpressure bounds, or the bus/server stops.
pub fn stream_to_writer<W: Write>(
    writer: &mut W,
    subscription: &mut EventSubscription,
    config: StreamConfig,
    shutdown: Option<&AtomicBool>,
) -> StreamExit {
    stream_with_probe(writer, subscription, config, shutdown, |_| false)
}

fn stream_with_probe<W: Write>(
    writer: &mut W,
    subscription: &mut EventSubscription,
    config: StreamConfig,
    shutdown: Option<&AtomicBool>,
    disconnected: impl Fn(&mut W) -> bool,
) -> StreamExit {
    if writer
        .write_all(&sse_handshake_response().to_bytes())
        .is_err()
        || writer.flush().is_err()
    {
        return StreamExit::IoError;
    }

    let mut last_activity = Instant::now();

    if subscription.session.as_mut().is_some_and(|s| s.revoked()) {
        return StreamExit::SessionEnded;
    }
    if let Some(reason) = subscription.take_pending_reset_reason() {
        let frame = format_stream_reset_frame(reason) + &subscription.recovery_frame(reason.as_str());
        if writer.write_all(frame.as_bytes()).is_err() || writer.flush().is_err() {
            return StreamExit::IoError;
        }
        last_activity = Instant::now();
    }

    loop {
        if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return StreamExit::Shutdown;
        }
        let mut wait = next_stream_wait(last_activity, Instant::now(), config.heartbeat_interval);
        if let Some(session) = &subscription.session {
            wait = wait.min(session.remaining());
        }
        // Detect a departed reader without sending extra heartbeats or changing
        // the activity clock. Publications still wake the condvar immediately.
        wait = wait.min(Duration::from_millis(SHUTDOWN_POLL_INTERVAL_MS));
        let delivery = subscription.next_delivery(wait, shutdown);
        // Check after waking, before writing even a queued replay or lag frame.
        if subscription.session.as_mut().is_some_and(|s| s.revoked()) {
            return StreamExit::SessionEnded;
        }
        match delivery {
            Delivery::Event(ev) => {
                let frame = ev.frame();
                if writer.write_all(frame.as_bytes()).is_err() || writer.flush().is_err() {
                    return StreamExit::IoError;
                }
                if matches!(ev.event.event, LiveEvent::DaemonDraining { .. }) {
                    return StreamExit::Shutdown;
                }
                last_activity = Instant::now();
            }
            Delivery::Timeout => {
                if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return StreamExit::Shutdown;
                }
                if disconnected(writer) {
                    return StreamExit::IoError;
                }
                let now = Instant::now();
                if crate::http_guards::reserve_heartbeat(&mut last_activity, now, config.heartbeat_interval) {
                    // Emit an unsequenced heartbeat frame only after a full idle window so
                    // flowing real events suppress redundant keep-alives and never overwrite
                    // the client's Last-Event-ID or evict real events from the replay ring.
                    let frame = format_live_event_frame(None, &LiveEvent::heartbeat_now());
                    if writer.write_all(frame.as_bytes()).is_err() || writer.flush().is_err() {
                        return StreamExit::IoError;
                    }
                }
            }
            Delivery::Lagged => {
                let frame = format_lagged_frame() + &subscription.recovery_frame("subscriber_lagged");
                let _ = writer.write_all(frame.as_bytes());
                let _ = writer.flush();
                return StreamExit::Lagged;
            }
            Delivery::Closed => {
                return if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    StreamExit::Shutdown
                } else {
                    StreamExit::BusClosed
                };
            }
        }
    }
}

/// Stream an accepted SSE subscription over a loopback [`std::net::TcpStream`] with bounded write timeout.
pub fn serve_sse_stream(
    stream: impl Into<crate::tls::HttpStream>,
    mut subscription: EventSubscription,
    config: StreamConfig,
    shutdown: Option<&AtomicBool>,
) -> StreamExit {
    let mut stream = stream.into();
    let _ = stream.set_nodelay(true);
    if stream
        .set_write_timeout(Some(config.write_timeout))
        .is_err()
    {
        return StreamExit::IoError;
    }
    let exit = stream_with_probe(&mut stream, &mut subscription, config, shutdown, |socket| {
        // The SSE worker owns the socket. Restore blocking writes after each peek.
        if socket.set_nonblocking(true).is_err() {
            return true;
        }
        let peek = socket.peek(&mut [0]);
        socket.set_nonblocking(false).is_err()
            || match peek {
                Ok(n) => n == 0,
                Err(e) => !matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ),
            }
    });
    let _ = stream.shutdown(std::net::Shutdown::Write);
    exit
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::thread;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn recovery_data(text: &str) -> Value {
        let marker = "event: resnapshot_required\ndata: ";
        assert_eq!(text.matches(marker).count(), 1);
        serde_json::from_str(text.split_once(marker).unwrap().1.lines().next().unwrap()).unwrap()
    }

    #[test]
    fn malformed_cursor_requires_recovery_but_absent_cursor_starts_live() {
        let bus = EventBus::new();
        assert!(bus.subscribe(request_cursor(Some("broken"))).unwrap().replay_truncated());
        assert!(!bus.subscribe(request_cursor(None)).unwrap().replay_truncated());
    }

    #[test]
    fn replay_and_live_share_stable_domain_metadata_without_duplicates() {
        let bus = EventBus::new();
        let first = bus.publish(LiveEvent::heartbeat_now());
        let second = bus.publish(LiveEvent::LocalReadingUpdated {
            snapshot: json!({}), updated_at: None,
        });
        let mut sub = bus.subscribe(Some(LastEventId::with_epoch(bus.epoch(), first.id))).unwrap();
        let third = bus.publish(LiveEvent::heartbeat_now());
        assert_eq!((first.revision, second.revision, third.revision), (1, 1, 2));
        for expected in [second, third] {
            let Some(RecvOutcome::Event(actual)) = sub.try_recv() else { panic!("missing event") };
            assert_eq!(actual.to_sse_frame(), expected.to_sse_frame());
            let frame = actual.to_sse_frame();
            let data: Value = serde_json::from_str(frame.split_once("data: ").unwrap().1).unwrap();
            assert_eq!(data["transport"]["cursor"], actual.wire_id());
            assert_eq!(data["transport"]["revision"], actual.revision);
        }
        assert_eq!(sub.try_recv(), None);
    }

    #[test]
    fn live_coalescing_preserves_barriers_and_fresher_readings() {
        let bus = EventBus::with_config(BusConfig {
            subscriber_queue_capacity: 4, ..BusConfig::default()
        }).unwrap();
        let mut sub = bus.subscribe(None).unwrap();
        let reading = |second| LiveEvent::LocalReadingUpdated {
            snapshot: json!({"updated_at": format!("2026-12-01T00:00:0{second}Z")}),
            updated_at: None,
        };
        bus.publish(reading(1));
        let latest = bus.publish(reading(2));
        let barrier = bus.publish(LiveEvent::ThreadMessageDelta {
            thread_id: "thread".into(), message_id: "message".into(),
            delta: "chunk".into(), done: false,
        });
        let fresh = bus.publish(reading(4));
        let stale = bus.publish(reading(3));
        let bytes: usize = [&latest, &barrier, &fresh, &stale]
            .iter().map(|event| event.to_sse_frame().len()).sum();
        assert_eq!(sub.inner.state.lock().unwrap().queue.usage().bytes, bytes);
        for event in [latest, barrier, fresh, stale] {
            assert_eq!(sub.try_recv(), Some(RecvOutcome::Event(Box::new(event))));
        }
        assert_eq!(sub.try_recv(), None);
        assert_eq!(bus.replay_since(0).len(), 5);
    }

    #[test]
    fn fanout_and_replay_share_a_single_encoded_frame() {
        let bus = EventBus::default();
        let mut a = bus.subscribe(None).unwrap();
        let mut b = bus.subscribe(None).unwrap();
        let original = bus.publish(LiveEvent::heartbeat_now());
        let mut replay = bus
            .subscribe(Some(LastEventId::with_epoch(bus.epoch(), 0)))
            .unwrap();
        let receive = |s: &mut EventSubscription| match s.next_delivery(Duration::ZERO, None) {
            Delivery::Event(ev) => ev,
            _ => panic!("missing event"),
        };
        let first = receive(&mut a);
        assert!(first.frame.get().is_none());
        assert_eq!(first.frame(), original.to_sse_frame());
        assert!(Arc::ptr_eq(&first, &receive(&mut b)));
        assert!(Arc::ptr_eq(&first, &receive(&mut replay)));
    }

    #[test]
    fn default_slots_reclaim_on_disconnect_and_overflow() {
        let bus = EventBus::new();
        let mut slots: Vec<_> = (0..64).map(|_| bus.subscribe(None).unwrap()).collect();
        assert!(matches!(bus.subscribe(None), Err(SubscribeError::TooManySubscribers)));
        slots.pop();
        slots.push(bus.subscribe(None).unwrap());
        for _ in 0..DEFAULT_SUBSCRIBER_QUEUE_CAPACITY {
            bus.publish(LiveEvent::heartbeat_now());
        }
        assert_eq!(slots[0].inner.state.lock().unwrap().queue.usage().items, DEFAULT_SUBSCRIBER_QUEUE_CAPACITY);
        bus.publish(LiveEvent::heartbeat_now());
        assert_eq!(slots[0].inner.state.lock().unwrap().queue.usage().items, 0);
        assert_eq!(bus.subscriber_count(), 0);
        let replacement = bus.subscribe(None).unwrap();
        drop(slots);
        assert_eq!(bus.subscriber_count(), 1);
        drop(replacement);
        assert_eq!(bus.subscriber_count(), 0);
    }

    fn bearer() -> BearerToken {
        BearerToken::new(TOKEN).unwrap()
    }

    fn req(method: &str, path: &str, extra: &str) -> Vec<u8> {
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}\r\n").into_bytes()
    }

    #[test]
    fn live_event_variants_serialize_with_deterministic_wire_framing() {
        let cases = [
            (
                1,
                "thread_message_delta",
                LiveEvent::ThreadMessageDelta {
                    thread_id: "thr-1".into(),
                    message_id: "msg-9".into(),
                    delta: "hello world".into(),
                    done: false,
                },
            ),
            (
                2,
                "delegate_state_changed",
                LiveEvent::DelegateStateChanged {
                    task_id: "task-42".into(),
                    state: "result_available".into(),
                    summary: Some("completed cleanly".into()),
                },
            ),
            (
                3,
                "local_reading_updated",
                LiveEvent::LocalReadingUpdated {
                    snapshot: json!({"weekly_pct": 12.5, "level": "under"}),
                    updated_at: Some("2026-12-06T12:00:00+00:00".into()),
                },
            ),
            (
                4,
                "heartbeat",
                LiveEvent::Heartbeat {
                    timestamp: "2026-12-06T12:00:05+00:00".into(),
                },
            ),
        ];

        for (id, expected_name, event) in cases {
            assert_eq!(event.event_name(), expected_name);
            let seq = SequencedEvent {
                epoch: "0123456789abcdef".into(),
                id,
                revision: 1,
                published_at_ms: 1_797_000_005_000,
                event: event.clone(),
            };
            let frame = seq.to_sse_frame();
            assert!(
                frame.ends_with("\n\n"),
                "frame must end with \\n\\n: {frame:?}"
            );
            let lines: Vec<&str> = frame.strip_suffix("\n\n").unwrap().split('\n').collect();
            assert_eq!(lines.len(), 3, "expected id/event/data lines: {lines:?}");
            assert_eq!(lines[0], format!("id: 0123456789abcdef-{id}"));
            assert_eq!(lines[1], format!("event: {expected_name}"));
            let data_json = lines[2].strip_prefix("data: ").expect("data prefix");
            let parsed: LiveEvent = serde_json::from_str(data_json).unwrap();
            assert_eq!(parsed, event);
        }
    }

    #[test]
    fn daemon_draining_flushes_one_terminal_frame_without_credentials() {
        let bus = EventBus::new();
        let mut sub = bus.subscribe(None).unwrap();
        bus.publish(LiveEvent::DaemonDraining {
            reason: "private detail".into(),
            peers: vec![
                "https://desk.tailnet.example:8444".into(),
                "https://user:secret@peer.test".into(),
                "https://peer.test/?token=secret".into(),
                "http://peer.test".into(),
            ],
        });
        bus.close();
        let mut out = Vec::new();
        let exit = stream_to_writer(&mut out, &mut sub, StreamConfig::default(), None);
        assert_eq!(exit, StreamExit::Shutdown);
        let text = String::from_utf8(out).unwrap();
        let (_, data) = text.split_once("event: daemon_draining\ndata: ").unwrap();
        let value: Value = serde_json::from_str(data).unwrap();
        assert_eq!(value["type"], "daemon_draining");
        assert_eq!(value["reason"], "shutdown");
        assert_eq!(value["peers"], json!(["https://desk.tailnet.example:8444"]));
    }

    #[test]
    fn local_reading_updated_sanitizes_secrets_before_broadcast() {
        let bus = EventBus::new();
        let leak = ["sk", "-ant-", "abcdefghijklmnop"].concat();
        let published = bus.publish(LiveEvent::LocalReadingUpdated {
            snapshot: json!({
                "weekly_pct": 42.0,
                "api_key": leak,
                "accessToken": "secret-val",
                "instance": "private-daemon-id",
                "api_key_env": "ANTHROPIC_API_KEY",
                "api_key_present": true,
                "upstream": "https://user:hunter2@api.example.com/v1"
            }),
            updated_at: Some("2026-12-06T12:00:00+00:00".into()),
        });
        let frame = published.to_sse_frame();
        assert!(frame.contains("\"weekly_pct\":42.0"));
        assert!(frame.contains("\"api_key_env\":\"ANTHROPIC_API_KEY\""));
        assert!(frame.contains("\"api_key_present\":true"));
        assert!(!frame.contains("sk-ant-"));
        assert!(!frame.contains("secret-val"));
        assert!(!frame.contains("private-daemon-id"));
        assert!(!frame.contains("hunter2"));
    }

    #[test]
    fn crlf_and_control_char_injection_is_strictly_sanitized() {
        let dirty_id = "42\r\ndata: injected\n\nevent: admin\0\u{2028}\u{2029}";
        let dirty_event = "heartbeat\r\nid: 999\ndata: forged\x0b\x0c\u{0085}";
        let dirty_data = "line1\r\nevent: forged\n\nid: 999\rline4";

        let clean_id = sanitize_sse_field(dirty_id);
        assert!(!clean_id.contains(['\r', '\n', '\0', '\u{2028}', '\u{2029}']));
        let clean_event = sanitize_sse_field(dirty_event);
        assert!(!clean_event.contains(['\r', '\n', '\0', '\x0b', '\x0c', '\u{0085}']));

        let frame = format_sse_frame(Some(dirty_id), Some(dirty_event), dirty_data);
        assert!(frame.ends_with("\n\n"));
        assert!(!frame.contains('\r'));
        assert!(!frame.contains('\0'));

        let body = frame.strip_suffix("\n\n").unwrap();
        let lines: Vec<&str> = body.split('\n').collect();
        // Exactly 1 id line, 1 event line, and 5 data lines (including the empty line from \n\n).
        assert_eq!(lines.len(), 7, "{lines:?}");
        assert_eq!(lines[0], format!("id: {clean_id}"));
        assert_eq!(lines[1], format!("event: {clean_event}"));
        assert_eq!(lines[2], "data: line1");
        assert_eq!(lines[3], "data: event: forged");
        assert_eq!(lines[4], "data: ");
        assert_eq!(lines[5], "data: id: 999");
        assert_eq!(lines[6], "data: line4");

        // All-control id/event are omitted rather than emitting blank fields.
        let bare = format_sse_frame(Some("\r\n\0"), Some("\n\r"), "ok");
        assert_eq!(bare, "data: ok\n\n");

        // Comments are also sanitized to a single line.
        let comment = format_sse_comment("keepalive\r\nevent: evil\ndata: x");
        assert!(!comment.contains('\r'));
        assert_eq!(comment.matches('\n').count(), 2);
        assert!(comment.starts_with(':'));
        assert!(comment.ends_with("\n\n"));
    }

    #[test]
    fn parse_last_event_id_accepts_epoch_seq_and_legacy_and_rejects_malformed() {
        assert_eq!(
            parse_last_event_id(Some("deadbeef01234567-42")),
            Some(LastEventId::with_epoch("deadbeef01234567", 42))
        );
        assert_eq!(
            parse_last_event_id(Some("  abc123-0\t")),
            Some(LastEventId::with_epoch("abc123", 0))
        );
        assert_eq!(parse_last_event_id(Some("0")), Some(LastEventId::legacy(0)));
        assert_eq!(parse_last_event_id(Some("1")), Some(LastEventId::legacy(1)));
        assert_eq!(
            parse_last_event_id(Some("  64\t")),
            Some(LastEventId::legacy(64))
        );
        assert_eq!(
            parse_last_event_id(Some(&u64::MAX.to_string())),
            Some(LastEventId::legacy(u64::MAX))
        );
        for bad in [
            None,
            Some(""),
            Some("   "),
            Some("-1"),
            Some("+1"),
            Some("epoch-"),
            Some("-42"),
            Some("ep_bad-1"),
            Some("ep-1-2"),
            Some("12abc"),
            Some("1\r\n2"),
            Some("1\0"),
            Some("999999999999999999999999999999"),
        ] {
            assert_eq!(parse_last_event_id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn last_event_id_replay_uses_bounded_ring_buffer_without_gaps_or_duplicates() {
        const {
            assert!(DEFAULT_REPLAY_CAPACITY == 32);
            assert!(DEFAULT_REPLAY_CAPACITY > 0);
        }

        let bus = EventBus::with_config(BusConfig {
            replay_capacity: 4,
            subscriber_queue_capacity: 8,
            max_subscribers: 8,
        })
        .unwrap();
        let epoch = bus.epoch().to_owned();

        for i in 1..=6 {
            let ev = bus.publish(LiveEvent::DelegateStateChanged {
                task_id: format!("task-{i}"),
                state: "result_available".into(),
                summary: None,
            });
            assert_eq!(ev.epoch, epoch);
            assert_eq!(ev.id, i);
        }
        assert_eq!(bus.latest_id(), 6);
        assert_eq!(bus.replay_len(), 4); // Ring retains only 3, 4, 5, 6.

        // Reconnect at matching epoch id=4 -> replays 5, 6 without truncation, then receives live 7.
        let mut sub_recent = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 4)))
            .unwrap();
        assert!(!sub_recent.replay_truncated());
        assert_eq!(sub_recent.stream_reset_reason(), None);
        bus.publish(LiveEvent::Heartbeat {
            timestamp: "2026-12-06T12:01:00Z".into(),
        });
        assert_eq!(
            sub_recent.try_recv().map(|o| match o {
                RecvOutcome::Event(e) => e.id,
                other => panic!("unexpected {other:?}"),
            }),
            Some(5)
        );
        assert_eq!(
            sub_recent.try_recv().map(|o| match o {
                RecvOutcome::Event(e) => e.id,
                other => panic!("unexpected {other:?}"),
            }),
            Some(6)
        );
        assert_eq!(
            sub_recent.try_recv().map(|o| match o {
                RecvOutcome::Event(e) => e.id,
                other => panic!("unexpected {other:?}"),
            }),
            Some(7)
        );
        assert_eq!(sub_recent.try_recv(), None);

        // Reconnect at evicted id=1 -> marks truncated with ReplayEvicted and replays available 4, 5, 6, 7.
        let mut sub_old = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 1)))
            .unwrap();
        assert!(sub_old.replay_truncated());
        assert_eq!(
            sub_old.stream_reset_reason(),
            Some(StreamResetReason::ReplayEvicted)
        );
        let mut ids = Vec::new();
        while let Some(RecvOutcome::Event(ev)) = sub_old.try_recv() {
            ids.push(ev.id);
        }
        assert_eq!(ids, vec![4, 5, 6, 7]);

        // Reconnect at exact latest id -> no replay, no reset, only live events.
        let mut sub_caught_up = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 7)))
            .unwrap();
        assert!(!sub_caught_up.replay_truncated());
        assert_eq!(sub_caught_up.stream_reset_reason(), None);
        assert_eq!(sub_caught_up.try_recv(), None);

        // Reconnect at future id -> marks truncated with SequenceAhead, no replay.
        let mut sub_future = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 999)))
            .unwrap();
        assert!(sub_future.replay_truncated());
        assert_eq!(
            sub_future.stream_reset_reason(),
            Some(StreamResetReason::SequenceAhead)
        );
        assert_eq!(sub_future.try_recv(), None);

        // Reconnect with mismatched epoch or legacy bare seq -> fails closed with EpochMismatch.
        let mut sub_wrong_epoch = bus
            .subscribe(Some(LastEventId::with_epoch("other00000000000", 4)))
            .unwrap();
        assert!(sub_wrong_epoch.replay_truncated());
        assert_eq!(
            sub_wrong_epoch.stream_reset_reason(),
            Some(StreamResetReason::EpochMismatch)
        );
        assert_eq!(sub_wrong_epoch.try_recv(), None);

        let mut sub_legacy = bus.subscribe(Some(LastEventId::legacy(4))).unwrap();
        assert!(sub_legacy.replay_truncated());
        assert_eq!(
            sub_legacy.stream_reset_reason(),
            Some(StreamResetReason::EpochMismatch)
        );
        assert_eq!(sub_legacy.try_recv(), None);

        // replay_since helper matches ring buffer contents.
        let snapshot: Vec<u64> = bus.replay_since(5).into_iter().map(|e| e.id).collect();
        assert_eq!(snapshot, vec![6, 7]);
    }

    #[test]
    fn reconnect_stream_reset_frames_and_lagged_terminal_frame() {
        // 1. Simulated restart (new EventBus has a distinct epoch) -> stream_reset (epoch_mismatch).
        let bus_before = EventBus::new();
        let ev1 = bus_before.publish(LiveEvent::Heartbeat {
            timestamp: "2026-12-06T12:00:00Z".into(),
        });
        let bus_after = EventBus::new();
        assert_ne!(bus_before.epoch(), bus_after.epoch());
        bus_after.publish(LiveEvent::Heartbeat {
            timestamp: "2026-12-06T12:00:01Z".into(),
        });
        let mut sub_restart = bus_after
            .subscribe(parse_last_event_id(Some(&ev1.wire_id())))
            .unwrap();
        assert!(sub_restart.replay_truncated());
        assert_eq!(
            sub_restart.stream_reset_reason(),
            Some(StreamResetReason::EpochMismatch)
        );
        bus_after.close();
        let mut out = Vec::new();
        let exit = stream_to_writer(
            &mut out,
            &mut sub_restart,
            StreamConfig {
                heartbeat_interval: None,
                write_timeout: Duration::from_secs(1),
            },
            None,
        );
        assert_eq!(exit, StreamExit::BusClosed);
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("\r\n\r\nevent: stream_reset\ndata: {\"reason\":\"epoch_mismatch\"}\n\n"),
            "{text:?}"
        );

        // 2. Future Last-Event-ID -> stream_reset (sequence_ahead).
        let bus = EventBus::new();
        let ep = bus.epoch().to_owned();
        bus.publish(LiveEvent::Heartbeat {
            timestamp: "2026-12-06T12:00:02Z".into(),
        });
        let mut sub_future = bus
            .subscribe(Some(LastEventId::with_epoch(&ep, 99)))
            .unwrap();
        bus.close();
        let mut out = Vec::new();
        assert_eq!(
            stream_to_writer(
                &mut out,
                &mut sub_future,
                StreamConfig {
                    heartbeat_interval: None,
                    write_timeout: Duration::from_secs(1),
                },
                None,
            ),
            StreamExit::BusClosed
        );
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("\r\n\r\nevent: stream_reset\ndata: {\"reason\":\"sequence_ahead\"}\n\n"),
            "{text:?}"
        );

        // 3. Evicted ring gap + replay_capacity == 0 -> stream_reset (replay_evicted).
        let bus_zero = EventBus::with_config(BusConfig {
            replay_capacity: 0,
            subscriber_queue_capacity: 4,
            max_subscribers: 4,
        })
        .unwrap();
        let ep_zero = bus_zero.epoch().to_owned();
        bus_zero.publish(LiveEvent::Heartbeat {
            timestamp: "2026-12-06T12:00:03Z".into(),
        });
        let mut sub_zero = bus_zero
            .subscribe(Some(LastEventId::with_epoch(&ep_zero, 0)))
            .unwrap();
        assert!(sub_zero.replay_truncated());
        assert_eq!(
            sub_zero.stream_reset_reason(),
            Some(StreamResetReason::ReplayEvicted)
        );
        bus_zero.close();
        let mut out = Vec::new();
        assert_eq!(
            stream_to_writer(
                &mut out,
                &mut sub_zero,
                StreamConfig {
                    heartbeat_interval: None,
                    write_timeout: Duration::from_secs(1),
                },
                None,
            ),
            StreamExit::BusClosed
        );
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("\r\n\r\nevent: stream_reset\ndata: {\"reason\":\"replay_evicted\"}\n\n"),
            "{text:?}"
        );

        // 4. Slow-consumer lag eviction -> emits terminal lagged frame before closing.
        let bus_lag = EventBus::with_config(BusConfig {
            replay_capacity: 8,
            subscriber_queue_capacity: 1,
            max_subscribers: 4,
        })
        .unwrap();
        let mut sub_lag = bus_lag.subscribe(None).unwrap();
        for i in 1..=2 {
            bus_lag.publish(LiveEvent::ThreadMessageDelta {
                thread_id: "t".into(),
                message_id: format!("m-{i}"),
                delta: "x".into(),
                done: false,
            });
        }
        let mut out = Vec::new();
        assert_eq!(
            stream_to_writer(
                &mut out,
                &mut sub_lag,
                StreamConfig {
                    heartbeat_interval: None,
                    write_timeout: Duration::from_secs(1),
                },
                None,
            ),
            StreamExit::Lagged
        );
        let text = String::from_utf8(out).unwrap();
        let metadata = recovery_data(&text);
        assert_eq!(metadata["reason"], "subscriber_lagged");
        assert_eq!(metadata["current_cursor"], format_event_id(bus_lag.epoch(), 2));
        assert!(
            text.contains("\r\n\r\nevent: lagged\ndata: {\"reason\":\"subscriber_lagged\"}\n\n"),
            "{text:?}"
        );
    }

    #[test]
    fn slow_consumer_is_cleanly_evicted_while_fast_consumer_keeps_receiving() {
        let bus = EventBus::with_config(BusConfig {
            replay_capacity: 16,
            subscriber_queue_capacity: 3,
            max_subscribers: 8,
        })
        .unwrap();

        let mut fast = bus.subscribe(None).unwrap();
        let mut slow = bus.subscribe(None).unwrap();
        assert_eq!(bus.subscriber_count(), 2);

        // Fill up to exact capacity (3) without evicting slow consumer.
        for i in 1..=3 {
            bus.publish(LiveEvent::ThreadMessageDelta {
                thread_id: "t1".into(),
                message_id: "m1".into(),
                delta: format!("chunk-{i}"),
                done: false,
            });
        }
        assert_eq!(bus.subscriber_count(), 2);

        // Fast consumer drains all 3; slow consumer reads nothing.
        for i in 1..=3 {
            match fast.try_recv() {
                Some(RecvOutcome::Event(ev)) => assert_eq!(ev.id, i),
                other => panic!("expected event {i}, got {other:?}"),
            }
        }

        // Publishing the 4th event overflows slow consumer's bounded queue (3).
        bus.publish(LiveEvent::ThreadMessageDelta {
            thread_id: "t1".into(),
            message_id: "m1".into(),
            delta: "chunk-4".into(),
            done: true,
        });
        assert_eq!(bus.subscriber_count(), 1);
        assert_eq!(slow.try_recv(), Some(RecvOutcome::Lagged));
        assert_eq!(
            slow.recv_timeout(Duration::from_millis(50)),
            RecvOutcome::Lagged
        );

        // Fast consumer continues uninterrupted.
        match fast.try_recv() {
            Some(RecvOutcome::Event(ev)) => assert_eq!(ev.id, 4),
            other => panic!("expected event 4, got {other:?}"),
        }
    }

    #[test]
    fn max_subscribers_cap_and_drop_cleanup() {
        let bus = EventBus::with_config(BusConfig {
            replay_capacity: 4,
            subscriber_queue_capacity: 4,
            max_subscribers: 2,
        })
        .unwrap();

        let s1 = bus.subscribe(None).unwrap();
        let _s2 = bus.subscribe(None).unwrap();
        assert_eq!(bus.subscriber_count(), 2);
        assert_eq!(
            bus.subscribe(None).err(),
            Some(SubscribeError::TooManySubscribers)
        );

        drop(s1);
        assert_eq!(bus.subscriber_count(), 1);
        let _s3 = bus.subscribe(None).unwrap();
        assert_eq!(bus.subscriber_count(), 2);
    }

    #[test]
    fn bus_config_rejects_zero_queue_or_subscriber_limit() {
        assert!(
            EventBus::with_config(BusConfig {
                replay_capacity: 0,
                subscriber_queue_capacity: 1,
                max_subscribers: 1,
            })
            .is_ok()
        );
        assert!(
            EventBus::with_config(BusConfig {
                replay_capacity: 4,
                subscriber_queue_capacity: 0,
                max_subscribers: 1,
            })
            .is_err()
        );
        assert!(
            EventBus::with_config(BusConfig {
                replay_capacity: 4,
                subscriber_queue_capacity: 1,
                max_subscribers: 0,
            })
            .is_err()
        );
    }

    #[test]
    fn bus_close_wakes_blocked_subscribers_and_rejects_new_ones() {
        let bus = EventBus::new();
        let mut sub = bus.subscribe(None).unwrap();
        let handle = thread::spawn(move || sub.recv_timeout(Duration::from_secs(5)));
        thread::sleep(Duration::from_millis(20));
        bus.close();
        assert!(bus.is_closed());
        assert_eq!(handle.join().unwrap(), RecvOutcome::Closed);
        assert_eq!(bus.subscribe(None).err(), Some(SubscribeError::BusClosed));
    }

    #[test]
    fn shutdown_notify_all_wakes_waiting_subscriber_immediately() {
        let bus = EventBus::new();
        let mut sub = bus.subscribe(None).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let started = Instant::now();
        let handle =
            thread::spawn(move || sub.recv_timeout_until(Duration::from_secs(15), Some(&flag)));
        thread::sleep(Duration::from_millis(20));
        shutdown.store(true, Ordering::Release);
        bus.notify_all();
        assert_eq!(handle.join().unwrap(), RecvOutcome::Closed);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "shutdown wakeup should not wait for heartbeat interval"
        );
    }

    #[test]
    fn authorize_stream_request_checks_auth_method_headers_and_last_event_id() {
        let tok = bearer();
        let auth_hdr = format!("Authorization: Bearer {TOKEN}\r\n");

        // Missing or wrong bearer -> 401.
        for bad in [
            req("GET", SSE_STREAM_PATH, ""),
            req("GET", SSE_STREAM_PATH, "Authorization: Bearer wrong\r\n"),
            req("POST", SSE_STREAM_PATH, ""),
        ] {
            match authorize_stream_request(&bad, Some(&tok)) {
                StreamRequestOutcome::Reject(r) => {
                    assert_eq!(r.status, 401);
                    assert_eq!(r.header("www-authenticate"), Some("Bearer"));
                    assert!(!String::from_utf8_lossy(&r.body).contains(TOKEN));
                }
                other => panic!("expected 401 reject, got {other:?}"),
            }
        }

        // Wrong method with valid auth -> 405.
        match authorize_stream_request(&req("POST", SSE_STREAM_PATH, &auth_hdr), Some(&tok)) {
            StreamRequestOutcome::Reject(r) => {
                assert_eq!(r.status, 405);
                assert_eq!(r.header("allow"), Some("GET, HEAD"));
            }
            other => panic!("expected 405 reject, got {other:?}"),
        }

        // Duplicate Last-Event-ID -> 400.
        let dup = req(
            "GET",
            SSE_STREAM_PATH,
            &format!("{auth_hdr}Last-Event-ID: 1\r\nLast-Event-ID: 2\r\n"),
        );
        match authorize_stream_request(&dup, Some(&tok)) {
            StreamRequestOutcome::Reject(r) => {
                assert_eq!(r.status, 400);
                assert!(String::from_utf8_lossy(&r.body).contains("duplicate_last_event_id"));
            }
            other => panic!("expected 400 reject, got {other:?}"),
        }

        // Non-loopback host -> 400.
        let evil =
            format!("GET {SSE_STREAM_PATH} HTTP/1.1\r\nHost: evil.example\r\n{auth_hdr}\r\n");
        match authorize_stream_request(evil.as_bytes(), Some(&tok)) {
            StreamRequestOutcome::Reject(r) => assert_eq!(r.status, 400),
            other => panic!("expected 400 reject, got {other:?}"),
        }

        // Valid HEAD -> 200 SSE headers, empty body.
        match authorize_stream_request(&req("HEAD", SSE_STREAM_PATH, &auth_hdr), Some(&tok)) {
            StreamRequestOutcome::Head(r) => {
                assert_eq!(r.status, 200);
                assert!(r.body.is_empty());
                assert_eq!(r.header("content-type"), Some("text/event-stream"));
                assert_eq!(r.header("cache-control"), Some("no-cache"));
                assert_eq!(r.header("x-accel-buffering"), Some("no"));
            }
            other => panic!("expected Head, got {other:?}"),
        }

        // Valid GET with Last-Event-ID -> Stream { last_event_id: Some(LastEventId) }.
        let valid = req(
            "GET",
            SSE_STREAM_PATH,
            &format!("{auth_hdr}Last-Event-ID: abcdef0123456789-12\r\n"),
        );
        assert_eq!(
            authorize_stream_request(&valid, Some(&tok)),
            StreamRequestOutcome::Stream {
                last_event_id: Some(LastEventId::with_epoch("abcdef0123456789", 12)),
            }
        );

        let valid_legacy = req(
            "GET",
            SSE_STREAM_PATH,
            &format!("{auth_hdr}Last-Event-ID: 12\r\n"),
        );
        assert_eq!(
            authorize_stream_request(&valid_legacy, Some(&tok)),
            StreamRequestOutcome::Stream {
                last_event_id: Some(LastEventId::legacy(12)),
            }
        );
    }

    #[test]
    fn stream_to_writer_writes_sse_headers_replays_and_exits_on_bus_close() {
        let bus = EventBus::new();
        let epoch = bus.epoch().to_owned();
        bus.publish(LiveEvent::DelegateStateChanged {
            task_id: "d-1".into(),
            state: "working".into(),
            summary: None,
        });
        bus.publish(LiveEvent::DelegateStateChanged {
            task_id: "d-1".into(),
            state: "result_available".into(),
            summary: Some("done".into()),
        });
        let mut sub = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 1)))
            .unwrap();
        bus.close();

        let mut out = Vec::new();
        let exit = stream_to_writer(
            &mut out,
            &mut sub,
            StreamConfig {
                heartbeat_interval: None,
                write_timeout: Duration::from_secs(1),
            },
            None,
        );
        assert_eq!(exit, StreamExit::BusClosed);
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(text.contains("Content-Type: text/event-stream\r\n"));
        assert!(text.contains("Cache-Control: no-cache\r\n"));
        assert!(text.contains("X-Accel-Buffering: no\r\n"));
        assert!(text.contains(&format!(
            "\r\n\r\nid: {epoch}-2\nevent: delegate_state_changed\ndata: "
        )));
        assert!(text.contains("\"result_available\""));
        assert!(!text.contains(&format!("id: {epoch}-1\n")));
        assert!(!text.contains("event: stream_reset"));
    }

    #[test]
    fn try_publish_rejects_oversized_events_without_retaining_or_broadcasting() {
        let bus = EventBus::new();
        let mut sub = bus.subscribe(None).unwrap();

        let oversized_string = LiveEvent::ThreadMessageDelta {
            thread_id: "thr-big".into(),
            message_id: "msg-big".into(),
            delta: "a".repeat(64 * 1024),
            done: false,
        };
        assert_eq!(
            bus.try_publish(oversized_string),
            Err(PublishError::PayloadTooLarge {
                max_bytes: MAX_EVENT_PAYLOAD_BYTES,
            })
        );

        let oversized_json = LiveEvent::LocalReadingUpdated {
            snapshot: json!({
                "blob": "x".repeat(64 * 1024),
                "weekly_pct": 55.0,
            }),
            updated_at: Some("2026-12-06T12:00:00Z".into()),
        };
        assert_eq!(
            bus.try_publish(oversized_json),
            Err(PublishError::PayloadTooLarge {
                max_bytes: MAX_EVENT_PAYLOAD_BYTES,
            })
        );

        assert_eq!(bus.latest_id(), 0);
        assert_eq!(bus.replay_len(), 0);
        assert_eq!(sub.try_recv(), None);

        // Normal event publishes unchanged and is delivered to subscribers + replay ring.
        let normal = LiveEvent::ThreadMessageDelta {
            thread_id: "thr-ok".into(),
            message_id: "msg-ok".into(),
            delta: "hello".into(),
            done: true,
        };
        let seq = bus.try_publish(normal.clone()).unwrap();
        assert_eq!(seq.id, 1);
        assert_eq!(seq.event, normal);
        assert_eq!(bus.latest_id(), 1);
        assert_eq!(bus.replay_len(), 1);
        assert_eq!(sub.try_recv(), Some(RecvOutcome::Event(Box::new(seq))));
    }

    #[test]
    fn publish_bounds_oversized_events_before_replay_ring_and_subscriber_queues() {
        let bus = EventBus::with_config(BusConfig {
            replay_capacity: 8,
            subscriber_queue_capacity: 8,
            max_subscribers: 4,
        })
        .unwrap();
        let mut sub = bus.subscribe(None).unwrap();

        let oversized_cases = vec![
            LiveEvent::ThreadMessageDelta {
                thread_id: "😀".repeat(8 * 1024),
                message_id: "m".repeat(8 * 1024),
                delta: "z".repeat(64 * 1024),
                done: true,
            },
            LiveEvent::DelegateStateChanged {
                task_id: "task-oversized".into(),
                state: "working".into(),
                summary: Some("s".repeat(64 * 1024)),
            },
            LiveEvent::LocalReadingUpdated {
                snapshot: json!({ "huge": "j".repeat(64 * 1024) }),
                updated_at: Some("2026-12-06T12:00:00Z".into()),
            },
            LiveEvent::Heartbeat {
                timestamp: "t".repeat(64 * 1024),
            },
        ];

        for event in oversized_cases {
            let expected_name = event.event_name();
            let published = bus.publish(event);
            assert_eq!(published.event.event_name(), expected_name);
            let serialized = serde_json::to_vec(&published.event).unwrap();
            assert!(
                serialized.len() <= MAX_EVENT_PAYLOAD_BYTES,
                "published {expected_name} exceeded cap: {} > {MAX_EVENT_PAYLOAD_BYTES}",
                serialized.len()
            );

            match sub.try_recv() {
                Some(RecvOutcome::Event(received)) => {
                    assert_eq!(*received, published);
                    let recv_bytes = serde_json::to_vec(&received.event).unwrap();
                    assert!(recv_bytes.len() <= MAX_EVENT_PAYLOAD_BYTES);
                }
                other => panic!("expected bounded event for {expected_name}, got {other:?}"),
            }
        }

        // Verify the replay ring itself only retains bounded payloads.
        let replayed = bus.replay_since(0);
        assert_eq!(replayed.len(), 4);
        let mut total_replay_bytes = 0usize;
        for ev in &replayed {
            let len = serde_json::to_vec(&ev.event).unwrap().len();
            assert!(len <= MAX_EVENT_PAYLOAD_BYTES);
            total_replay_bytes += len;
        }
        assert!(total_replay_bytes <= bus.config().replay_capacity * MAX_EVENT_PAYLOAD_BYTES);
    }

    #[test]
    fn transport_counts_toward_payload_limit_and_bounds_correlation() {
        let bus = EventBus::new();
        let delta_event = |delta| LiveEvent::ThreadMessageDelta {
            thread_id: "t".into(),
            message_id: "x".repeat(MAX_CORRELATION_ID_BYTES - 1) + "\u{1f30a}",
            delta,
            done: false,
        };
        let overhead = serde_json::to_vec(&delta_event(String::new())).unwrap().len();
        let exact_event = delta_event("k".repeat(MAX_EVENT_PAYLOAD_BYTES - overhead));
        assert_eq!(
            serde_json::to_vec(&exact_event).unwrap().len(),
            MAX_EVENT_PAYLOAD_BYTES
        );
        assert!(matches!(
            bus.try_publish(exact_event.clone()),
            Err(PublishError::PayloadTooLarge { .. })
        ));
        let published = bus.publish(exact_event);
        assert_eq!((published.id, published.revision), (1, 1));
        let frame = published.to_sse_frame();
        let data = frame.split_once("data: ").unwrap().1.trim_end();
        assert!(data.len() <= MAX_EVENT_PAYLOAD_BYTES);
        let json: Value = serde_json::from_str(data).unwrap();
        assert!(json["delta"].as_str().unwrap().contains("truncated"));
        assert_eq!(json["transport"]["cursor"], published.wire_id());

        let normal = delta_event("ok".into());
        let frame = bus.try_publish(normal).unwrap().to_sse_frame();
        let data = frame.split_once("data: ").unwrap().1.trim_end();
        let json: Value = serde_json::from_str(data).unwrap();
        assert_eq!(
            json["transport"]["correlation_id"],
            "x".repeat(MAX_CORRELATION_ID_BYTES - 1)
        );

        // Both publications use single-digit IDs and revisions.
        let full = delta_event("k".repeat(MAX_EVENT_PAYLOAD_BYTES - data.len() + 2));
        let frame = bus.try_publish(full).unwrap().to_sse_frame();
        assert_eq!(frame.split_once("data: ").unwrap().1.trim_end().len(), MAX_EVENT_PAYLOAD_BYTES);

        let one_over = delta_event("k".repeat(MAX_EVENT_PAYLOAD_BYTES - overhead + 1));
        assert_eq!(
            serde_json::to_vec(&one_over).unwrap().len(),
            MAX_EVENT_PAYLOAD_BYTES + 1
        );
        let bounded = bus.publish(one_over);
        match &bounded.event {
            LiveEvent::ThreadMessageDelta { delta, .. } => {
                assert!(delta.contains("truncated"));
            }
            other => panic!("expected ThreadMessageDelta, got {other:?}"),
        }
        assert!(serde_json::to_vec(&bounded.event).unwrap().len() <= MAX_EVENT_PAYLOAD_BYTES);
    }

    #[test]
    fn default_replay_capacity_is_bounded_at_32() {
        assert_eq!(DEFAULT_REPLAY_CAPACITY, 32);
        let bus = EventBus::new();
        assert_eq!(bus.config().replay_capacity, 32);
        let epoch = bus.epoch().to_owned();

        let total = DEFAULT_REPLAY_CAPACITY as u64 + 10;
        for i in 1..=total {
            bus.publish(LiveEvent::DelegateStateChanged {
                task_id: format!("task-{i}"),
                state: "result_available".into(),
                summary: None,
            });
        }
        assert_eq!(bus.latest_id(), total);
        assert_eq!(bus.replay_len(), DEFAULT_REPLAY_CAPACITY);

        // Ring retains 11..=42; id = 9 means event 10 was evicted -> stream_reset.
        let evicted = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 9)))
            .unwrap();
        assert!(evicted.replay_truncated());
        assert_eq!(
            evicted.stream_reset_reason(),
            Some(StreamResetReason::ReplayEvicted)
        );

        // id = 10 is the oldest resumable boundary (next event 11 is still in the ring).
        let mut retained = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 10)))
            .unwrap();
        assert!(!retained.replay_truncated());
        assert_eq!(retained.stream_reset_reason(), None);
        let mut replayed = Vec::new();
        while let Some(RecvOutcome::Event(ev)) = retained.try_recv() {
            replayed.push(ev.id);
        }
        assert_eq!(replayed, (11..=total).collect::<Vec<_>>());
    }

    #[test]
    fn delta_keys_cannot_reconstruct_missing_message_chunks() {
        const {
            assert!(SSE_DELTA_KEY_RING_CAPACITY == 50);
        }
        let bus = EventBus::new();
        let epoch = bus.epoch().to_owned();

        // Publish a burst larger than DEFAULT_REPLAY_CAPACITY across 3 active keys so early
        // events are evicted from the 32-event replay ring while every changed key's latest
        // state remains inside the replay ring.
        const BURST_ROUNDS: usize = 20;
        for round in 1..=BURST_ROUNDS {
            bus.publish(LiveEvent::ThreadMessageDelta {
                thread_id: "thr-stream".into(),
                message_id: "msg-1".into(),
                delta: format!("chunk-{round}"),
                done: round == BURST_ROUNDS,
            });
            bus.publish(LiveEvent::DelegateStateChanged {
                task_id: "del-1".into(),
                state: if round == BURST_ROUNDS {
                    "result_available".into()
                } else {
                    "working".into()
                },
                summary: Some(format!("step-{round}")),
            });
            bus.publish(LiveEvent::LocalReadingUpdated {
                snapshot: json!({ "weekly_pct": round }),
                updated_at: Some("2026-12-09T12:00:00Z".into()),
            });
        }
        let total = (BURST_ROUNDS * 3) as u64;
        assert_eq!(bus.latest_id(), total);
        assert_eq!(bus.replay_len(), DEFAULT_REPLAY_CAPACITY);
        assert_eq!(bus.delta_key_len(), 3);

        // Client last saw seq 5, well behind the 32-event replay ring (29..=60).
        // The index knows the newest keys but cannot recover incremental text.
        let changed = bus.delta_keys_since(5).expect("within 50-key delta window");
        let changed_names: Vec<String> = changed.iter().map(|(k, _)| k.as_key_string()).collect();
        assert_eq!(
            changed_names,
            vec!["thread:thr-stream", "delegate:del-1", "reading:local"]
        );
        assert_eq!(
            changed.iter().map(|(_, seq)| *seq).collect::<Vec<_>>(),
            vec![total - 2, total - 1, total]
        );

        let mut sub = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 5)))
            .unwrap();
        assert!(sub.replay_truncated());
        assert_eq!(sub.stream_reset_reason(), Some(StreamResetReason::ReplayEvicted));

        bus.close();
        let mut out = Vec::new();
        let exit = stream_to_writer(
            &mut out,
            &mut sub,
            StreamConfig {
                heartbeat_interval: None,
                write_timeout: Duration::from_secs(1),
            },
            None,
        );
        assert_eq!(exit, StreamExit::BusClosed);
        let text = String::from_utf8(out).unwrap();
        let recovery = recovery_data(&text);
        assert_eq!(recovery["oldest_available_cursor"], format!("{epoch}-29"));
        assert_eq!(recovery["current_cursor"], format!("{epoch}-{total}"));
        assert_eq!(recovery["reason"], "replay_evicted");
    }

    #[test]
    fn delta_key_ring_enforces_50_key_cap_and_fails_closed_after_eviction() {
        let bus = EventBus::new();
        let epoch = bus.epoch().to_owned();

        // Publish more distinct keys than SSE_DELTA_KEY_RING_CAPACITY.
        let total_keys = SSE_DELTA_KEY_RING_CAPACITY + 10;
        for i in 1..=total_keys {
            bus.publish(LiveEvent::DelegateStateChanged {
                task_id: format!("task-cap-{i}"),
                state: "working".into(),
                summary: None,
            });
        }
        assert_eq!(bus.delta_key_len(), SSE_DELTA_KEY_RING_CAPACITY);
        assert!(bus.delta_keys_since(5).is_none());
        assert!(bus.delta_keys_since(10).is_some());

        // Cursor predating evicted keys must fail closed with ReplayEvicted.
        let evicted = bus
            .subscribe(Some(LastEventId::with_epoch(&epoch, 5)))
            .unwrap();
        assert!(evicted.replay_truncated());
        assert_eq!(
            evicted.stream_reset_reason(),
            Some(StreamResetReason::ReplayEvicted)
        );

        // Even within the 50-key cap, if one changed key's latest event fell off the replay
        // ring while another key burst past it, subscribe must fail closed to avoid data loss.
        let bus_mixed = EventBus::new();
        let mixed_epoch = bus_mixed.epoch().to_owned();
        let stale_ev = bus_mixed.publish(LiveEvent::DelegateStateChanged {
            task_id: "del-stale".into(),
            state: "result_available".into(),
            summary: Some("finished".into()),
        });
        for i in 1..=(DEFAULT_REPLAY_CAPACITY + 5) {
            bus_mixed.publish(LiveEvent::LocalReadingUpdated {
                snapshot: json!({ "tick": i }),
                updated_at: Some("2026-12-09T12:00:00Z".into()),
            });
        }
        assert_eq!(bus_mixed.delta_key_len(), 2);
        let sub_mixed = bus_mixed
            .subscribe(Some(LastEventId::with_epoch(
                &mixed_epoch,
                stale_ev.id - 1,
            )))
            .unwrap();
        assert!(sub_mixed.replay_truncated());
        assert_eq!(
            sub_mixed.stream_reset_reason(),
            Some(StreamResetReason::ReplayEvicted)
        );
    }

    #[test]
    fn idle_only_heartbeats_suppress_keepalive_during_event_flow_and_emit_when_idle() {
        const {
            assert!(SSE_HEARTBEAT_IDLE_SECS == 20);
        }
        assert_eq!(
            DEFAULT_HEARTBEAT_INTERVAL,
            Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS)
        );

        let t0 = Instant::now();
        let window = Some(Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS));
        assert!(!should_emit_idle_heartbeat(
            t0,
            t0 + Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS - 1),
            window
        ));
        assert!(should_emit_idle_heartbeat(
            t0,
            t0 + Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS),
            window
        ));
        assert!(!should_emit_idle_heartbeat(
            t0,
            t0 + Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS * 2),
            None
        ));
        assert_eq!(
            next_stream_wait(t0, t0 + Duration::from_secs(5), window),
            Duration::from_secs(SSE_HEARTBEAT_IDLE_SECS - 5)
        );
        assert_eq!(
            next_stream_wait(t0, t0, None),
            Duration::from_millis(SHUTDOWN_POLL_INTERVAL_MS)
        );

        // 1. Real events flowing faster than the idle window suppress all heartbeats.
        // Keep the idle window generous relative to event cadence so shared CI scheduler
        // jitter does not fire a spurious heartbeat between rapid deltas.
        const ACTIVE_EVENT_INTERVAL: Duration = Duration::from_millis(15);
        const ACTIVE_CLOSE_GRACE: Duration = Duration::from_millis(15);
        const ACTIVE_HEARTBEAT_IDLE_WINDOW: Duration = Duration::from_millis(300);
        let active_bus = EventBus::new();
        let mut active_sub = active_bus.subscribe(None).unwrap();
        let producer_bus = active_bus.clone();
        let producer = thread::spawn(move || {
            for i in 1..=6 {
                producer_bus.publish(LiveEvent::ThreadMessageDelta {
                    thread_id: "thr-active".into(),
                    message_id: "msg-active".into(),
                    delta: format!("tok-{i}"),
                    done: i == 6,
                });
                thread::sleep(ACTIVE_EVENT_INTERVAL);
            }
            thread::sleep(ACTIVE_CLOSE_GRACE);
            producer_bus.close();
        });
        let mut active_out = Vec::new();
        let active_exit = stream_to_writer(
            &mut active_out,
            &mut active_sub,
            StreamConfig {
                heartbeat_interval: Some(ACTIVE_HEARTBEAT_IDLE_WINDOW),
                write_timeout: Duration::from_secs(1),
            },
            None,
        );
        producer.join().unwrap();
        assert_eq!(active_exit, StreamExit::BusClosed);
        let active_text = String::from_utf8(active_out).unwrap();
        assert_eq!(
            active_text.matches("event: thread_message_delta\n").count(),
            6,
            "{active_text:?}"
        );
        assert!(
            !active_text.contains("event: heartbeat\n"),
            "active event stream must suppress redundant heartbeats: {active_text:?}"
        );

        // 2. Truly idle stream emits unsequenced keepalive heartbeats after idle window.
        let idle_bus = EventBus::new();
        let mut idle_sub = idle_bus.subscribe(None).unwrap();
        let closer_bus = idle_bus.clone();
        let closer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(130));
            closer_bus.close();
        });
        let mut idle_out = Vec::new();
        let idle_exit = stream_to_writer(
            &mut idle_out,
            &mut idle_sub,
            StreamConfig {
                heartbeat_interval: Some(Duration::from_millis(40)),
                write_timeout: Duration::from_secs(1),
            },
            None,
        );
        closer.join().unwrap();
        assert_eq!(idle_exit, StreamExit::BusClosed);
        let idle_text = String::from_utf8(idle_out).unwrap();
        assert!(
            idle_text.contains("event: heartbeat\ndata: "),
            "idle stream must emit heartbeat after idle window: {idle_text:?}"
        );
        assert!(
            !idle_text.contains("\nid: "),
            "idle heartbeat must remain unsequenced: {idle_text:?}"
        );
    }
}
