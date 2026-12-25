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
pub use recovery::{RecoveredStatus, SseStatusRecovery};
use recovery::is_truncated_status;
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
                queue: LiveStreamCoalescer::new(capacity, capacity.saturating_mul(MAX_EVENT_PAYLOAD_BYTES + MAX_FRAME_OVERHEAD_BYTES)),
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
            last_estop: Arc::new(Mutex::new(false)),
            on_estop: Arc::default(),
            inner: Arc::new(BusInner {
                epoch: generate_bus_epoch(),
                config,
                state: Mutex::new(BusState {
                    next_id: 0,
                    revisions: HashMap::new(),
                    next_sub_id: 0,
                    closed: false,
                    replay: ReplayRing::new(config.replay_capacity, config.replay_max_bytes),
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
        if let Some(key) = sequenced.event.delta_key() {
            record_delta_key(&mut state, key, sequenced.id, SSE_DELTA_KEY_RING_CAPACITY);
        }
        let reading = match &sequenced.event {
            LiveEvent::LocalReadingUpdated { snapshot, updated_at }
                if snapshot.is_object() && !is_truncated_status(snapshot) =>
                SseStatusRecovery::parse_timestamp(snapshot, updated_at.as_deref()),
            _ => None,
        };
        state.replay.push(ReplayEntry {
            id: sequenced.id,
            wire_bytes,
            reading_at: reading,
            broadcast: Arc::clone(&broadcast),
        });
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
            q.last_reading = q.last_reading.max(reading);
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
                if cursor.seq < state.replay.evicted_through() {
                    replay_truncated = true;
                    stream_reset_reason = Some(StreamResetReason::ReplayEvicted);
                }
                replay_backlog.extend(state.replay.after(cursor.seq).cloned());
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
            open_requests: None,
        })
    }

    /// Snapshot all retained events with `id > last_event_id` without registering a subscriber.
    pub fn replay_since(&self, last_event_id: u64) -> Vec<SequencedEvent> {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .replay
            .after(last_event_id)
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
    /// Open approval and secret references. `None` sends no `open_requests` frames.
    pub(crate) open_requests: Option<OpenRequestFeed>,
}

#[derive(Serialize)]
struct ResnapshotRequired {
    reason: &'static str,
    oldest_available_cursor: Option<String>,
    current_cursor: String,
    /// True when events after the client's cursor are gone. A lagged reader can still resume.
    replay_truncated: bool,
}

impl EventSubscription {
    fn recovery_frame(&self, reason: &'static str) -> String {
        let state = self.bus.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let recovery = ResnapshotRequired {
            reason,
            oldest_available_cursor: state.replay.oldest().map(|ev| ev.event.wire_id()),
            current_cursor: format_event_id(self.bus.epoch(), state.next_id),
            replay_truncated: self.replay_truncated && reason != LAGGED_REASON,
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

#[cfg(test)]
#[path = "sse_live_tests.rs"]
mod live_tests;

#[test]
fn subscription_timeout_returns_public_recv_outcome_in_all_profiles() {
    let mut subscription = EventBus::new().subscribe(None).unwrap();
    let result: RecvOutcome = subscription.recv_timeout(std::time::Duration::ZERO);
    assert_eq!(result, RecvOutcome::Timeout);
}

#[cfg(test)]
mod tests;
