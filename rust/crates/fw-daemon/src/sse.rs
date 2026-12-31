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

use crate::bearer::BearerToken;
use chrono::{DateTime, FixedOffset, Utc};
use fw_http_proto as http;
use fw_http_proto::Response;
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

mod open_requests;
mod replay_ring;
mod stream_query;
pub use open_requests::{OPEN_REQUESTS_EVENT, OPEN_REQUESTS_MAX_BYTES, OPEN_REQUESTS_REFRESH};
pub(crate) use open_requests::{OpenRequestFeed, OpenRequestHub};
use replay_ring::{ReplayEntry, ReplayRing};
pub(crate) use stream_query::stream_cursor;

/// Canonical route for the bearer-authenticated SSE event stream.
pub const SSE_STREAM_PATH: &str = "/v1/events/stream";
/// Default number of recent sequenced events retained for `Last-Event-ID` replay.
/// Gaps beyond this window require a fresh snapshot.
pub const DEFAULT_REPLAY_CAPACITY: usize = 512;
/// Default byte bound on retained events. A full replay, one `open_requests` frame
/// ([`OPEN_REQUESTS_MAX_BYTES`]) and 64 KiB of other frames fit the 512 KiB the desktop
/// client reads at once.
pub const DEFAULT_REPLAY_MAX_BYTES: usize = 384 * 1024;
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
/// Room for the `id:`/`event:`/`data:` framing around one payload.
const MAX_FRAME_OVERHEAD_BYTES: usize = 128;
/// Control SSE `event:` name emitted when `Last-Event-ID` cannot be seamlessly resumed.
pub const STREAM_RESET_EVENT: &str = "stream_reset";
/// Recovery metadata for a missing cursor or slow reader.
pub const RESNAPSHOT_REQUIRED_EVENT: &str = "resnapshot_required";
pub const LAGGED_EVENT: &str = "lagged";
const LAGGED_REASON: &str = "subscriber_lagged";

const MAX_CORRELATION_ID_BYTES: usize = 128;
const TRUNCATED_FIELD_MAX_BYTES: usize = 128;
const TRUNCATED_SHORT_FIELD_MAX_BYTES: usize = 64;

mod events;
mod recovery;
mod stream;

pub use events::*;
use recovery::is_truncated_status;
pub use recovery::{RecoveredStatus, SseStatusRecovery};
pub use stream::*;

/// Bounds controlling memory and concurrency of an [`EventBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusConfig {
    /// Maximum number of recent events retained for `Last-Event-ID` replay (`0` disables replay).
    pub replay_capacity: usize,
    /// Maximum encoded bytes of the events retained for replay. A larger event empties the ring.
    pub replay_max_bytes: usize,
    /// Maximum unread live events queued per subscriber before clean eviction (must be >= 1).
    pub subscriber_queue_capacity: usize,
    /// Hard cap on simultaneous active subscribers (must be >= 1).
    pub max_subscribers: usize,
}

impl Default for BusConfig {
    fn default() -> Self {
        Self {
            replay_capacity: DEFAULT_REPLAY_CAPACITY,
            replay_max_bytes: DEFAULT_REPLAY_MAX_BYTES,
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

use crate::live_stream_coalescer::{EntityFamily, LiveStreamCoalescer};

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
                queue: LiveStreamCoalescer::new(
                    capacity,
                    capacity.saturating_mul(MAX_EVENT_PAYLOAD_BYTES + MAX_FRAME_OVERHEAD_BYTES),
                ),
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
    replay: ReplayRing,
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

pub(crate) fn generate_bus_epoch() -> String {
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
    pub(crate) last_estop: Arc<Mutex<bool>>,
    pub(crate) on_estop: Arc<std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>>,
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

#[cfg(test)]
#[path = "sse_live_tests.rs"]
mod live_tests;

#[cfg(test)]
mod tests;

include!("sse/bus.rs");
