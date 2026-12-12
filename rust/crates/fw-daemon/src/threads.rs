//! Persistent, schema-versioned local store for standalone threads and delegate runs.
//!
//! Records live under `<daemon_state_dir>/sessions/{threads,delegates,clear-events}/<id>.json`.
//! Thread messages live in sibling JSONL logs. Metadata, delegate, and clear-events writes go through [`crate::storage::atomic`] after verifying no symlink or
//! NTFS reparse point sits in the directory chain; every read uses strict JSON parsing
//! (rejecting duplicate keys, non-finite numbers, unknown fields, and wrong schema
//! versions) and fails closed on malformed data or unsafe IDs.
//!
//! Submission deduplication is inspired by earendil-works/pi (MIT License, see NOTICE).
#![forbid(unsafe_code)]

use crate::{
    context_policy::ContextPolicy,
    storage::{atomic, ensure_dir_no_reparse, nonce, read, verify_dir_no_reparse},
};
mod restart;

use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Maximum number of successfully queued request IDs retained per daemon.
pub const MAX_TRACKED_REQUEST_IDS: usize = 1024;
/// Seconds a successful request ID stays eligible for deduplication, subject to capacity.
pub const REQUEST_ID_DEDUP_TTL_SECS: u64 = 300;

/// Delivery policy for a follow-up submitted when the target has no running turn.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IdleDispatchMode {
    #[default]
    Queue,
    #[serde(rename = "reject")]
    RejectWhenIdle,
}

impl IdleDispatchMode {
    pub(crate) fn rejects(self, target_active: bool) -> bool {
        self == Self::RejectWhenIdle && !target_active
    }
}

#[derive(Debug)]
struct RecordedSubmission {
    thread_id: String,
    request_id: String,
    accepted_at: Instant,
}

/// A process-local FIFO of accepted follow-ups. Callers synchronize lookup, enqueue
/// and recording under the same lock so a retry cannot submit the same action twice.
#[derive(Debug, Default)]
pub struct SubmissionDeduplicator {
    accepted: VecDeque<RecordedSubmission>,
}

impl SubmissionDeduplicator {
    pub(crate) fn contains(&mut self, thread_id: &str, request_id: &str, now: Instant) -> bool {
        let ttl = Duration::from_secs(REQUEST_ID_DEDUP_TTL_SECS);
        while self
            .accepted
            .front()
            .is_some_and(|entry| now.saturating_duration_since(entry.accepted_at) >= ttl)
        {
            self.accepted.pop_front();
        }
        self.accepted
            .iter()
            .any(|entry| entry.thread_id == thread_id && entry.request_id == request_id)
    }

    pub(crate) fn record_accepted(&mut self, thread_id: &str, request_id: &str, now: Instant) {
        if self.accepted.len() == MAX_TRACKED_REQUEST_IDS {
            self.accepted.pop_front();
        }
        self.accepted.push_back(RecordedSubmission {
            thread_id: thread_id.to_owned(),
            request_id: request_id.to_owned(),
            accepted_at: now,
        });
    }
}

/// Current on-disk schema version for persisted thread and delegate envelopes.
pub const STORE_SCHEMA_VERSION: u8 = 1;
/// Upper bound on a thread metadata file (including legacy inline records) or one log line.
pub const MAX_THREAD_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on a thread's complete JSONL file (16 MiB).
pub const MAX_THREAD_LOG_BYTES: u64 = 16 * 1024 * 1024;
/// Upper bound on a single persisted delegate file (256 KiB).
pub const MAX_DELEGATE_FILE_BYTES: usize = 256 * 1024;
/// Maximum number of clear audit events retained per thread.
pub const MAX_CLEAR_EVENTS: usize = 64;
/// Upper bound on a single persisted clear-events sidecar file (64 KiB).
pub const MAX_CLEAR_EVENTS_FILE_BYTES: usize = 64 * 1024;
/// Maximum length of a path-safe record identifier.
pub const MAX_ID_LEN: usize = 64;
/// Maximum length of a project identifier.
pub const MAX_PROJECT_ID_LEN: usize = 64;
/// Maximum length of a project output kind token.
pub const MAX_OUTPUT_KIND_LEN: usize = 64;
/// Maximum serialized byte size of optional structured message metadata (16 KiB).
pub const MAX_MESSAGE_METADATA_BYTES: usize = 16 * 1024;
/// Canonical role label for a per-project output feed thread.
pub const PROJECT_FEED_ROLE: &str = "project_feed";
/// Canonical provider label for the single Main Orchestrator (no extra agent spawned).
pub const MAIN_ORCHESTRATOR_PROVIDER: &str = "main_orchestrator";
/// Canonical model label for Main Orchestrator project feed threads.
pub const PROJECT_FEED_MODEL: &str = "orchestrator-feed";

/// Fixed ID of the permanent Main Console thread (Fleet Watch's default "main" thread).
pub const MAIN_CONSOLE_THREAD_ID: &str = "main-console";
/// Display title of the permanent Main Console thread.
pub const MAIN_CONSOLE_THREAD_TITLE: &str = "Main Console";
/// Thread `role` marking the Main Console (pinned first, never deletable or archivable).
pub const MAIN_CONSOLE_ROLE: &str = "main";
/// Harness target recorded on the auto-created Main Console thread: the daemon's real
/// default target, so default-config sends never hit `unknown_target`.
pub const MAIN_CONSOLE_PROVIDER: &str = crate::harness_api::DEFAULT_HARNESS_TARGET;
/// Harness model recorded on the auto-created Main Console thread (the default target's model).
pub const MAIN_CONSOLE_MODEL: &str = crate::native_harness::DEFAULT_BONSAI_MODEL;

/// True when `id` names the permanent Main Console thread.
pub fn is_main_console_id(id: &str) -> bool {
    id == MAIN_CONSOLE_THREAD_ID
}

/// True when `thread` is the permanent Main Console thread.
pub fn is_main_console(thread: &ThreadRecord) -> bool {
    is_main_console_id(&thread.id) || thread.role.as_deref() == Some(MAIN_CONSOLE_ROLE)
}
/// Maximum length of a thread title.
pub const MAX_TITLE_LEN: usize = 256;
/// Maximum length of a model identifier.
pub const MAX_MODEL_LEN: usize = 128;
/// Maximum length of a single message body (128 KiB).
pub const MAX_MESSAGE_CONTENT_BYTES: usize = 128 * 1024;
/// Maximum length of a delegate summary (32 KiB).
pub const MAX_SUMMARY_BYTES: usize = 32 * 1024;
/// Chunk size (16 KiB) for reverse-EOF seeking in bounded thread tail reads (`#48522`, `#48472`, `#48483`).
pub const TAIL_SEEK_CHUNK_BYTES: usize = 16 * 1024;
/// Default maximum character count for compacted settled delegate previews (`#48506`).
pub const SETTLED_PREVIEW_MAX_CHARS: usize = 200;

const COMPACTED_PREVIEW_ELLIPSIS: &str = "...";
const MIN_TAIL_PAGE_MAX_BYTES: usize = 1;
const NEWLINE_BYTE_LEN: usize = 1;
const WAKE_LANE_PRIORITY_DELEGATED_COMPLETION: u8 = 0;
const WAKE_LANE_PRIORITY_WAKE_NOTIFICATION: u8 = 1;
const WAKE_LANE_PRIORITY_USER_MESSAGE: u8 = 2;
const MESSAGE_META_RUN_ID_KEY: &str = "run_id";
const MESSAGE_META_DELEGATE_ID_KEY: &str = "delegate_id";

const SESSIONS_DIR: &str = "sessions";
const THREADS_DIR: &str = "threads";
const DELEGATES_DIR: &str = "delegates";
const CLEAR_EVENTS_DIR: &str = "clear-events";

/// Allowed message roles within a thread.
pub const VALID_MESSAGE_ROLES: [&str; 4] = ["user", "assistant", "system", "delegate"];

/// Windows reserved device names that must never be used as file stems.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Lifecycle state of a delegated child run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegateState {
    Starting,
    Working,
    Completed,
    Failed,
    Cancelled,
}

impl DelegateState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Starting => matches!(
                next,
                Self::Working | Self::Completed | Self::Failed | Self::Cancelled
            ),
            Self::Working => matches!(next, Self::Completed | Self::Failed | Self::Cancelled),
            Self::Completed | Self::Failed | Self::Cancelled => false,
        }
    }
}

impl fmt::Display for DelegateState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One message recorded inside a [`ThreadRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub partial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// Persistent standalone conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadRecord {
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starred: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

impl ThreadRecord {
    pub(crate) fn post_clear_messages(&self) -> (&[ThreadMessage], bool) {
        match self.clear_events.last() {
            Some(clear) => match self
                .messages
                .iter()
                .position(|m| m.id == clear.handoff_message_id)
            {
                Some(idx) => (&self.messages[idx..], true),
                // Fail closed: if a clear boundary exists but its handoff marker is absent,
                // never leak pre-clear messages into model context.
                None => (&[][..], false),
            },
            None => (&self.messages[..], false),
        }
    }
}

/// Changes to a thread's display and organization metadata.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadPatch {
    pub title: Option<String>,
    pub pinned: Option<bool>,
    pub starred: Option<bool>,
    pub archived: Option<bool>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadPreferences {
    title: Option<String>,
    pinned: bool,
    starred: bool,
    archived: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    settled_override: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snoozed_until_ms: Option<i64>,
}

/// Audit of a clear, persisted in two-phase, audit-first order with the replacement message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadClearEvent {
    pub cleared_at: String,
    pub cleared_count: usize,
    pub handoff_message_id: String,
}

/// Persistent delegated child run associated with a parent thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegateRun {
    pub id: String,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub worktree: Option<String>,
    pub state: DelegateState,
    #[serde(default)]
    pub summary: Option<String>,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_continuation: Option<crate::restart_continuation::ContinuationPlan>,
}

/// Bounded tail page of a thread loaded via reverse-EOF chunked seeking (`#48522`, `#48472`, `#48483`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadTailPage {
    /// Thread record whose `messages` field holds only the requested page slice
    /// in chronological order (oldest-to-newest within the page).
    pub thread: ThreadRecord,
    /// True when at least one older message exists before `thread.messages[0]`.
    pub has_more: bool,
    /// ID of the oldest message in this page, usable as `before_id` for the next older page.
    pub oldest_message_id: Option<String>,
    /// Total serialized message bytes included in this page.
    pub page_bytes: usize,
    /// Raw bytes read from the JSONL message log to assemble this page.
    pub bytes_scanned: u64,
}

/// Compact a settled delegate's summary to a bounded character preview for list/overview responses (`#48506`).
///
/// Only terminal non-failure runs (`Completed`, `Cancelled`) are compacted. In-flight runs
/// (`Starting`, `Working`) are left intact, and [`DelegateState::Failed`] error diagnostics
/// are **never** truncated regardless of `max_chars`.
pub fn compact_settled_delegate_preview(delegate: &DelegateRun, max_chars: usize) -> DelegateRun {
    let mut out = delegate.clone();
    if !delegate.state.is_terminal() || delegate.state == DelegateState::Failed {
        return out;
    }
    let Some(summary) = delegate.summary.as_deref() else {
        return out;
    };
    if summary.chars().count() <= max_chars {
        return out;
    }
    let compacted = if max_chars == 0 {
        String::new()
    } else {
        let ellipsis_chars = COMPACTED_PREVIEW_ELLIPSIS.chars().count();
        if max_chars <= ellipsis_chars {
            summary.chars().take(max_chars).collect()
        } else {
            let keep_chars = max_chars - ellipsis_chars;
            let prefix: String = summary.chars().take(keep_chars).collect();
            format!("{}{}", prefix.trim_end(), COMPACTED_PREVIEW_ELLIPSIS)
        }
    };
    out.summary = Some(compacted);
    out
}

/// Delivery priority lane for queued thread wake/steer items (`#52020`).
///
/// Priority order (`DelegatedCompletion` -> `WakeNotification` -> `UserMessage`) ensures
/// interactive user steers never overtake automatic wakes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeLane {
    /// Terminal completion or failure wake from a delegated child run (highest priority).
    DelegatedCompletion,
    /// Scheduled or system wake notification (middle priority).
    WakeNotification,
    /// Interactive user message or mid-turn steer (lowest priority).
    UserMessage,
}

impl WakeLane {
    /// Numeric priority rank (lower values drain first).
    pub const fn priority(self) -> u8 {
        match self {
            Self::DelegatedCompletion => WAKE_LANE_PRIORITY_DELEGATED_COMPLETION,
            Self::WakeNotification => WAKE_LANE_PRIORITY_WAKE_NOTIFICATION,
            Self::UserMessage => WAKE_LANE_PRIORITY_USER_MESSAGE,
        }
    }
}

/// Delivery lifecycle state for a queued wake item (`#51994`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeDeliveryState {
    Pending,
    SteeredQueued,
    Consumed,
    Interrupted,
}

/// One queued wake/steer entry scheduled for deterministic delivery into a parent thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeQueueItem {
    pub id: String,
    pub lane: WakeLane,
    /// Request timestamp in milliseconds since Unix epoch.
    pub requested_at_ms: i64,
    /// Monotonic enqueue sequence number for deterministic same-millisecond tie-breaking.
    pub sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub state: WakeDeliveryState,
}

/// Sort queued wake items deterministically across the 3 delivery lanes (`#52020`).
///
/// Ordering:
/// 1. [`WakeLane::priority`] ascending (`DelegatedCompletion` < `WakeNotification` < `UserMessage`).
/// 2. `requested_at_ms` ascending (FIFO by request time within each lane).
/// 3. `sequence` ascending, then `id` ascending for total deterministic stability.
pub fn sort_wake_queue(items: &mut [WakeQueueItem]) {
    items.sort_by(|a, b| {
        a.lane
            .priority()
            .cmp(&b.lane.priority())
            .then_with(|| a.requested_at_ms.cmp(&b.requested_at_ms))
            .then_with(|| a.sequence.cmp(&b.sequence))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Reopen any mid-turn `SteeredQueued` wake items that were never read before turn end (`#51994`).
/// Returns the number of items transitioned back to [`WakeDeliveryState::Pending`].
pub fn reopen_unread_steered_wakes(items: &mut [WakeQueueItem]) -> usize {
    let mut reopened = 0usize;
    for item in items {
        if item.state == WakeDeliveryState::SteeredQueued {
            item.state = WakeDeliveryState::Pending;
            reopened += 1;
        }
    }
    reopened
}

/// Extract the delegate run identifier from a [`ThreadMessage`]'s structured metadata,
/// checking `"run_id"` first and falling back to `"delegate_id"`.
pub fn message_run_id(message: &ThreadMessage) -> Option<&str> {
    let obj = message.metadata.as_ref()?.as_object()?;
    obj.get(MESSAGE_META_RUN_ID_KEY)
        .or_else(|| obj.get(MESSAGE_META_DELEGATE_ID_KEY))
        .and_then(|value| value.as_str())
        .filter(|id| !id.is_empty())
}

/// `HashMap`-backed `O(N)` run-grouped message lookup for delegate wait evaluation (`#50556`).
///
/// Constructed once per wait evaluation in a single linear pass over a thread's messages so
/// evaluating `M` delegated runs takes `O(N + M)` time instead of `O(N * M)` linear scans.
#[derive(Debug, Default)]
pub struct RunMessageIndex<'a> {
    by_run: HashMap<&'a str, Vec<&'a ThreadMessage>>,
}

impl<'a> RunMessageIndex<'a> {
    /// Group all messages with a non-empty `run_id` (or `delegate_id`) metadata key
    /// in a single `O(N)` pass while preserving chronological message order per run.
    pub fn from_messages(messages: &'a [ThreadMessage]) -> Self {
        let mut by_run: HashMap<&'a str, Vec<&'a ThreadMessage>> = HashMap::new();
        for message in messages {
            if let Some(run_id) = message_run_id(message) {
                by_run.entry(run_id).or_default().push(message);
            }
        }
        Self { by_run }
    }

    /// Return all messages associated with `run_id` in chronological order (`O(1)` lookup).
    pub fn messages_for_run(&self, run_id: &str) -> &[&'a ThreadMessage] {
        self.by_run.get(run_id).map_or(&[], Vec::as_slice)
    }

    /// Return the newest message associated with `run_id` (`O(1)` lookup).
    pub fn latest_for_run(&self, run_id: &str) -> Option<&'a ThreadMessage> {
        self.by_run
            .get(run_id)
            .and_then(|msgs| msgs.last().copied())
    }

    /// Return true when at least one message exists for `run_id` (`O(1)` lookup).
    pub fn has_messages_for_run(&self, run_id: &str) -> bool {
        self.by_run.contains_key(run_id)
    }

    /// Number of distinct run IDs present in the index.
    pub fn run_count(&self) -> usize {
        self.by_run.len()
    }
}

/// Group thread messages by delegate `run_id` into a `HashMap` in a single `O(N)` pass (`#50556`).
pub fn group_messages_by_run_id(
    messages: &[ThreadMessage],
) -> HashMap<&str, Vec<&ThreadMessage>> {
    RunMessageIndex::from_messages(messages).by_run
}

/// Parameters for creating a new [`ThreadRecord`].
#[derive(Debug, Clone)]
pub struct NewThread {
    pub id: Option<String>,
    pub title: String,
    pub provider: String,
    pub model: String,
    pub project_id: Option<String>,
}

/// Alias for [`NewThread`] matching request-style naming.
pub type CreateThreadRequest = NewThread;

/// Parameters for appending a new [`ThreadMessage`].
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub id: Option<String>,
    pub role: String,
    pub content: String,
    pub finish_reason: Option<String>,
    pub partial: bool,
}

/// Parameters for creating a new [`DelegateRun`].
#[derive(Debug, Clone)]
pub struct NewDelegate {
    pub id: Option<String>,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    pub worktree: Option<String>,
}

/// Errors returned by [`ThreadStore`].
#[derive(Debug)]
pub enum StoreError {
    InvalidInput(String),
    NotFound(String),
    AlreadyExists(String),
    HistoryChanged,
    InvalidTransition {
        from: DelegateState,
        to: DelegateState,
    },
    Corrupt(String),
    Io(io::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::AlreadyExists(msg) => write!(f, "already exists: {msg}"),
            Self::HistoryChanged => f.write_str("thread history changed since handoff"),
            Self::InvalidTransition { from, to } => {
                write!(f, "invalid delegate state transition: {from} -> {to}")
            }
            Self::Corrupt(msg) => write!(f, "corrupt store record: {msg}"),
            Self::Io(err) => write!(f, "store I/O error: {err}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// On-disk thread body without `clear_events`, keeping thread files readable by
/// older `#[serde(deny_unknown_fields)]` parsers on rollback.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredThreadBody {
    id: String,
    title: String,
    provider: String,
    model: String,
    created_at: String,
    updated_at: String,
    messages: Vec<ThreadMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
}

impl From<&ThreadRecord> for StoredThreadBody {
    fn from(thread: &ThreadRecord) -> Self {
        Self {
            id: thread.id.clone(),
            title: thread.title.clone(),
            provider: thread.provider.clone(),
            model: thread.model.clone(),
            created_at: thread.created_at.clone(),
            updated_at: thread.updated_at.clone(),
            messages: thread.messages.clone(),
            project_id: thread.project_id.clone(),
            role: thread.role.clone(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredThread {
    schema_version: u8,
    thread: StoredThreadBody,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_count: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPermissionCeiling {
    schema_version: u8,
    permission_ceiling: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredClearEvents {
    schema_version: u8,
    thread_id: String,
    clear_events: Vec<ThreadClearEvent>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredDelegate {
    schema_version: u8,
    delegate: DelegateRun,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredContextPolicy {
    schema_version: u8,
    context_policy: ContextPolicy,
}

/// Validate a path-safe record identifier.
///
/// IDs must be 1..=[`MAX_ID_LEN`] ASCII characters, start with an alphanumeric
/// character, contain only `[A-Za-z0-9_-]`, and never match a Windows reserved
/// device name. No separators, dots, colons, or control characters are permitted.
pub fn validate_id(id: &str) -> Result<(), StoreError> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(StoreError::InvalidInput(
            "id must be 1..=64 ASCII characters".into(),
        ));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(StoreError::InvalidInput(
            "id must start with an ASCII alphanumeric character".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(
            "id may only contain ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| id.eq_ignore_ascii_case(reserved))
    {
        return Err(StoreError::InvalidInput(
            "id must not be a reserved device name".into(),
        ));
    }
    Ok(())
}

/// Validate a message role against [`VALID_MESSAGE_ROLES`].
pub fn validate_role(role: &str) -> Result<(), StoreError> {
    if VALID_MESSAGE_ROLES.contains(&role) {
        Ok(())
    } else {
        Err(StoreError::InvalidInput(
            "role must be one of: user, assistant, system, delegate".into(),
        ))
    }
}

/// Validate an optional message finish reason (non-empty safe ASCII token, <= 64 chars).
pub fn validate_finish_reason(reason: &str) -> Result<(), StoreError> {
    if reason.is_empty() || reason.len() > 64 {
        return Err(StoreError::InvalidInput(
            "finish_reason must be 1..=64 characters".into(),
        ));
    }
    if !reason
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-.:/".contains(&b))
    {
        return Err(StoreError::InvalidInput(
            "finish_reason contains unsupported characters".into(),
        ));
    }
    Ok(())
}

/// Validate a model identifier (non-empty, safe printable ASCII, no leading `-`).
pub fn validate_model(model: &str) -> Result<(), StoreError> {
    if model.is_empty() || model.len() > MAX_MODEL_LEN {
        return Err(StoreError::InvalidInput(
            "model must be 1..=128 characters".into(),
        ));
    }
    if model.starts_with('-') {
        return Err(StoreError::InvalidInput(
            "model must not start with '-'".into(),
        ));
    }
    if !model
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._:/@-".contains(&b))
    {
        return Err(StoreError::InvalidInput(
            "model contains unsupported characters".into(),
        ));
    }
    Ok(())
}

fn validate_title(title: &str) -> Result<String, StoreError> {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TITLE_LEN {
        return Err(StoreError::InvalidInput(
            "title must be 1..=256 bytes after trimming".into(),
        ));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(StoreError::InvalidInput(
            "title must not contain control characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate a project identifier for per-project threads.
///
/// Project IDs must be 1..=[`MAX_PROJECT_ID_LEN`] ASCII characters from `[a-zA-Z0-9._-]`,
/// must not be `.` or contain `..` (preventing path traversal), and must not match a
/// Windows reserved device name. Slashes and whitespace are rejected by the charset.
pub fn validate_project_id(project_id: &str) -> Result<(), StoreError> {
    if project_id.is_empty() || project_id.len() > MAX_PROJECT_ID_LEN {
        return Err(StoreError::InvalidInput(
            "project_id must be 1..=64 ASCII characters".into(),
        ));
    }
    if !project_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(
            "project_id may only contain ASCII letters, digits, '.', '_' and '-'".into(),
        ));
    }
    if project_id == "." || project_id.contains("..") {
        return Err(StoreError::InvalidInput(
            "project_id must not be '.' or contain '..'".into(),
        ));
    }
    let stem = project_id.split('.').next().unwrap_or(project_id);
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return Err(StoreError::InvalidInput(
            "project_id must not be a reserved device name".into(),
        ));
    }
    Ok(())
}

/// Deterministically map a validated `project_id` to its single canonical output thread ID.
///
/// Clean `[A-Za-z0-9_-]` IDs up to 59 bytes map to `proj_<project_id>`. IDs containing `.`
/// or exceeding 59 bytes map to `proj_<sanitized_prefix>_<12-hex-sha256>` so the result
/// always satisfies [`validate_id`] (`<= 64` bytes, no dots) without collisions.
pub fn canonical_project_thread_id(project_id: &str) -> Result<String, StoreError> {
    validate_project_id(project_id)?;
    const PREFIX: &str = "proj_";
    let clean_charset = project_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    let id = if clean_charset && PREFIX.len() + project_id.len() <= MAX_ID_LEN {
        format!("{PREFIX}{project_id}")
    } else {
        let mut sanitized = String::with_capacity(project_id.len().min(46));
        for ch in project_id.chars().take(46) {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                sanitized.push(ch);
            } else {
                sanitized.push('_');
            }
        }
        let digest = Sha256::digest(project_id.as_bytes());
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut suffix = String::with_capacity(12);
        for byte in &digest[..6] {
            suffix.push(HEX[(byte >> 4) as usize] as char);
            suffix.push(HEX[(byte & 0x0f) as usize] as char);
        }
        format!("{PREFIX}{sanitized}_{suffix}")
    };
    validate_id(&id)?;
    Ok(id)
}

/// Validate a project output kind token (`1..=64` ASCII `[A-Za-z0-9_-]`).
pub fn validate_output_kind(kind: &str) -> Result<(), StoreError> {
    if kind.is_empty() || kind.len() > MAX_OUTPUT_KIND_LEN {
        return Err(StoreError::InvalidInput(
            "kind must be 1..=64 ASCII characters".into(),
        ));
    }
    if !kind
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(
            "kind may only contain ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    Ok(())
}

fn validate_message_metadata(metadata: &serde_json::Value) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec(metadata).map_err(io::Error::other)?;
    if bytes.len() > MAX_MESSAGE_METADATA_BYTES {
        return Err(StoreError::InvalidInput(
            "metadata exceeds maximum size of 16384 bytes".into(),
        ));
    }
    Ok(())
}

fn validate_thread_role(role: &str) -> Result<(), StoreError> {
    if role.is_empty() || role.len() > MAX_ID_LEN {
        return Err(StoreError::InvalidInput(
            "thread role must be 1..=64 ASCII characters".into(),
        ));
    }
    if !role
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(
            "thread role may only contain ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    Ok(())
}

fn validate_provider_name(provider: &str) -> Result<String, StoreError> {
    let normalized = provider.trim().to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "claude" | "codex" | "agy" | "bonsai" | "freehand"
    ) {
        Ok(normalized)
    } else {
        Err(StoreError::InvalidInput(
            "provider must be one of: claude, codex, agy, bonsai, freehand".into(),
        ))
    }
}

fn validate_thread_provider_name(provider: &str) -> Result<String, StoreError> {
    let normalized = provider.trim().to_ascii_lowercase();
    if normalized == MAIN_ORCHESTRATOR_PROVIDER {
        Ok(normalized)
    } else {
        validate_provider_name(provider)
    }
}

fn validate_worktree(worktree: Option<String>) -> Result<Option<String>, StoreError> {
    match worktree {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(StoreError::InvalidInput(
                    "worktree must not be empty when provided".into(),
                ));
            }
            if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(StoreError::InvalidInput(
                    "worktree must not contain control characters".into(),
                ));
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

fn validate_timestamp(ts: &str) -> Result<(), StoreError> {
    DateTime::parse_from_rfc3339(ts)
        .map(|_| ())
        .map_err(|_| StoreError::Corrupt("invalid RFC 3339 timestamp".into()))
}

pub(crate) fn generate_id(prefix: &str) -> Result<String, StoreError> {
    let hex = nonce()?;
    Ok(format!("{prefix}_{}", &hex[..24]))
}

fn parse_strict_record<T: for<'de> Deserialize<'de>>(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<T, StoreError> {
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let value = parse_strict(bytes, limits).map_err(|e| StoreError::Corrupt(e.to_string()))?;
    serde_json::from_value(value).map_err(|e| StoreError::Corrupt(e.to_string()))
}

fn normalize_handoff_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_handoff_secret_key(key: &str) -> bool {
    if secrets::is_forbidden_secret_field(key) {
        return true;
    }
    let norm = normalize_handoff_key(key);
    matches!(norm.as_str(), "pwd" | "passphrase")
        || norm.ends_with("pwd")
        || norm.ends_with("passphrase")
}

fn is_authorization_key(key: &str) -> bool {
    let norm = normalize_handoff_key(key);
    norm == "authorization" || norm.ends_with("authorization")
}

/// Redact secrets on one handoff line. Returns `(redacted_line, redact_next_non_empty)` where
/// `redact_next_non_empty` is true when a forbidden key appeared with an empty value at EOL.
fn redact_handoff_line(line: &str) -> (String, bool) {
    let line = secrets::redact_string(line);
    let mut redacted = String::new();
    let mut copied = 0;
    let mut redact_next_non_empty = false;
    for (sep, _) in line.match_indices([':', '=']) {
        if sep < copied {
            continue;
        }
        let before_sep = &line[..sep];
        let key_end = before_sep.trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '*' | '_')
        });
        let key = key_end
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            .next()
            .unwrap_or_default();
        if key.is_empty() || !is_handoff_secret_key(key) {
            continue;
        }

        let key_start = key_end.len() - key.len();
        let after_key_before_sep = &before_sep[key_end.len()..];
        let char_before_key = before_sep[..key_start]
            .trim_end_matches(['*', '_'])
            .chars()
            .last();
        let mut enclosing_quote = match char_before_key {
            Some(q @ ('"' | '\'' | '`')) if !after_key_before_sep.contains(q) => Some(q),
            _ => None,
        };

        // Skip closing markdown markup (`*`, `_`, or closing `` ` ``) immediately after `:` / `=`.
        let mut rest = &line[sep + 1..];
        loop {
            if let Some(next) = rest.strip_prefix('*').or_else(|| rest.strip_prefix('_')) {
                rest = next;
            } else if rest.starts_with('`') {
                let tick_run = rest.bytes().take_while(|&b| b == b'`').count();
                let after_ticks = &rest[tick_run..];
                let closes_key_code = after_ticks.is_empty()
                    || after_ticks
                        .starts_with(|c: char| c.is_whitespace() || matches!(c, '*' | '_'));
                if closes_key_code {
                    if enclosing_quote == Some('`') {
                        enclosing_quote = None;
                    }
                    rest = after_ticks;
                } else if enclosing_quote == Some('`') {
                    enclosing_quote = None;
                    rest = &rest[1..];
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        let value = rest.trim_start();
        let start = line.len() - value.len();

        let prefix = before_sep[..key_start].trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '-' | '*' | '_' | '`')
        });

        let trimmed_value =
            value.trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '_' | '`'));
        let is_lone_enclosing_quote = enclosing_quote
            .is_some_and(|q| trimmed_value.len() == q.len_utf8() && trimmed_value.starts_with(q));
        let value_is_empty = trimmed_value.is_empty() || is_lone_enclosing_quote;
        if value_is_empty {
            redact_next_non_empty = true;
            if copied == 0 && prefix.is_empty() {
                return (secrets::REDACTED.to_owned(), true);
            }
            continue;
        }

        let (keep_quote, length) =
            handoff_value_span(value, enclosing_quote, is_authorization_key(key));
        if length == 0 {
            continue;
        }
        let end = start + length;
        if copied == 0 && prefix.is_empty() && line[end..].trim().is_empty() {
            return (secrets::REDACTED.to_owned(), false);
        }
        redacted.push_str(&line[copied..start + keep_quote]);
        redacted.push_str(secrets::REDACTED);
        copied = end - keep_quote;
    }
    redacted.push_str(&line[copied..]);
    (redacted, redact_next_non_empty)
}

fn is_value_delimiter(ch: char, enclosing_quote: Option<char>) -> bool {
    ch.is_whitespace() || matches!(ch, ',' | ';' | '}' | ']' | ')') || Some(ch) == enclosing_quote
}

fn is_markdown_fence(line: &str) -> bool {
    let trimmed = line.trim();
    let Some(first) = trimmed.chars().next() else {
        return false;
    };
    if !matches!(first, '`' | '~') {
        return false;
    }
    let fence_len = trimmed.bytes().take_while(|&b| b == first as u8).count();
    if fence_len < 3 {
        return false;
    }
    let info = trimmed[fence_len..].trim();
    info.is_empty()
        || (info.len() <= 32
            && info
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.')))
}

// Return the value's byte length and whether to preserve its surrounding quotes.
fn handoff_value_span(
    value: &str,
    enclosing_quote: Option<char>,
    is_authorization: bool,
) -> (usize, usize) {
    if value.starts_with('`') {
        let open_len = value.bytes().take_while(|&b| b == b'`').count();
        let bytes = value.as_bytes();
        let mut idx = open_len;
        let mut escaped = false;
        while idx < bytes.len() {
            if escaped {
                escaped = false;
                let ch = value[idx..].chars().next().expect("idx within bounds");
                idx += ch.len_utf8();
                continue;
            }
            if bytes[idx] == b'\\' {
                escaped = true;
                idx += 1;
                continue;
            }
            if bytes[idx] == b'`' {
                let close_len = bytes[idx..].iter().take_while(|&&b| b == b'`').count();
                if close_len == open_len {
                    return (open_len, idx + close_len);
                }
                idx += close_len;
                continue;
            }
            let ch = value[idx..].chars().next().expect("idx within bounds");
            idx += ch.len_utf8();
        }
        return (0, value.len());
    }
    if let Some(quote @ ('"' | '\'')) = value.chars().next() {
        let qbyte = quote as u8;
        let open_len = value.bytes().take_while(|&b| b == qbyte).count();
        if open_len == 2
            && value[2..]
                .chars()
                .next()
                .is_none_or(|c| is_value_delimiter(c, enclosing_quote))
        {
            return (1, 2);
        }
        let bytes = value.as_bytes();
        let mut idx = open_len;
        let mut escaped = false;
        while idx < bytes.len() {
            if escaped {
                escaped = false;
                let ch = value[idx..].chars().next().expect("idx within bounds");
                idx += ch.len_utf8();
                continue;
            }
            if bytes[idx] == b'\\' {
                escaped = true;
                idx += 1;
                continue;
            }
            if bytes[idx] == qbyte {
                if open_len == 1 {
                    return (1, idx + 1);
                }
                let close_len = bytes[idx..].iter().take_while(|&&b| b == qbyte).count();
                let run_end = idx + close_len;
                let ends_cleanly = value[run_end..]
                    .chars()
                    .next()
                    .is_none_or(|c| is_value_delimiter(c, enclosing_quote));
                if close_len == open_len && ends_cleanly {
                    return (open_len, run_end);
                }
                idx = run_end;
                continue;
            }
            let ch = value[idx..].chars().next().expect("idx within bounds");
            idx += ch.len_utf8();
        }
        return (0, value.len());
    }
    if value.starts_with(['{', '[']) {
        let mut json =
            serde_json::Deserializer::from_str(value).into_iter::<serde::de::IgnoredAny>();
        return match json.next() {
            Some(Ok(_)) => (0, json.byte_offset()),
            _ => (0, value.len()),
        };
    }

    // Digest Authorization headers contain comma-separated parameters (username, nonce, response).
    let is_digest_auth = is_authorization
        && value
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("digest "));
    let mut end = value.len();
    let mut escaped = false;
    for (idx, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        let terminates = if is_digest_auth {
            Some(ch) == enclosing_quote
        } else {
            matches!(ch, ',' | ';' | '}' | ']') || Some(ch) == enclosing_quote
        };
        if terminates {
            end = idx;
            break;
        }
    }
    (0, value[..end].trim_end().len())
}

fn sanitize_handoff(summary: &str) -> Result<String, StoreError> {
    let summary = redact_portable(summary, MAX_SUMMARY_BYTES)?;
    if !summary.lines().any(|line| !line.trim().is_empty() && line != secrets::REDACTED) {
        return Err(StoreError::InvalidInput("handoff must contain safe summary text".into()));
    }
    Ok(summary)
}

pub(crate) fn redact_portable(summary: &str, limit: usize) -> Result<String, StoreError> {
    if summary.trim().is_empty() || summary.len() > limit
        || summary
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        || summary.contains("PRIVATE KEY-----")
    {
        return Err(StoreError::InvalidInput("invalid handoff summary".into()));
    }
    let mut redact_next_non_empty = false;
    let mut lines = Vec::new();
    for line in summary.trim().lines() {
        if redact_next_non_empty {
            if line.trim().is_empty() {
                lines.push(String::new());
                continue;
            }
            let (_, next_is_empty_secret_header) = redact_handoff_line(line);
            redact_next_non_empty = is_markdown_fence(line) || next_is_empty_secret_header;
            lines.push(secrets::REDACTED.to_owned());
            continue;
        }
        let (clean, next_secret) = redact_handoff_line(line);
        redact_next_non_empty = next_secret;
        lines.push(clean);
    }
    let summary = lines.join("\n");
    if summary.len() > limit {
        return Err(StoreError::InvalidInput("handoff too large".into()));
    }
    Ok(summary)
}

enum TailScanOutcome {
    Page {
        has_more: bool,
        page_bytes: usize,
        bytes_scanned: u64,
    },
    NeedsFullRecovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TailLineControl {
    Continue,
    NeedsFullRecovery,
}

struct ReverseTailScanState<'a> {
    max_bytes: usize,
    before_id: Option<&'a str>,
    cursor_found: bool,
    collected: Vec<ThreadMessage>,
    page_bytes: usize,
    has_more: bool,
    stop_early: bool,
    seen_ids: HashSet<String>,
    total_valid_lines_seen: usize,
    is_first_complete_line: bool,
    newest_created_at: Option<String>,
}

impl<'a> ReverseTailScanState<'a> {
    fn new(max_bytes: usize, before_id: Option<&'a str>) -> Self {
        Self {
            max_bytes,
            before_id,
            cursor_found: before_id.is_none(),
            collected: Vec::new(),
            page_bytes: 0,
            has_more: false,
            stop_early: false,
            seen_ids: HashSet::new(),
            total_valid_lines_seen: 0,
            is_first_complete_line: true,
            newest_created_at: None,
        }
    }

    fn ingest_line(&mut self, raw_line: &[u8]) -> Result<TailLineControl, StoreError> {
        if raw_line.len() + NEWLINE_BYTE_LEN > MAX_THREAD_FILE_BYTES {
            return Err(StoreError::Corrupt(
                "message log line exceeds storage limit".into(),
            ));
        }
        let parsed =
            parse_strict_record::<ThreadMessage>(raw_line, MAX_THREAD_FILE_BYTES).and_then(
                |message| {
                    ThreadStore::validate_stored_message(&message)?;
                    Ok(message)
                },
            );
        let message = match parsed {
            Ok(message) => message,
            Err(err) => {
                if self.is_first_complete_line {
                    return Ok(TailLineControl::NeedsFullRecovery);
                }
                return Err(err);
            }
        };
        self.is_first_complete_line = false;

        if !self.seen_ids.insert(message.id.clone()) {
            return Err(StoreError::Corrupt("duplicate message id in log".into()));
        }
        self.total_valid_lines_seen += 1;
        if self.newest_created_at.is_none() {
            self.newest_created_at = Some(message.created_at.clone());
        }

        if !self.cursor_found {
            if Some(message.id.as_str()) == self.before_id {
                self.cursor_found = true;
            }
            return Ok(TailLineControl::Continue);
        }

        let msg_bytes = serde_json::to_vec(&message)
            .map_err(io::Error::other)?
            .len();
        if self.page_bytes.saturating_add(msg_bytes) > self.max_bytes {
            if self.collected.is_empty() {
                return Err(StoreError::InvalidInput(
                    "thread message exceeds max_bytes page limit".into(),
                ));
            }
            self.has_more = true;
            self.stop_early = true;
            return Ok(TailLineControl::Continue);
        }

        self.page_bytes += msg_bytes;
        self.collected.push(message);
        Ok(TailLineControl::Continue)
    }
}

/// Atomic, schema-versioned local store for threads and delegate runs.
#[derive(Debug, Clone)]
pub struct ThreadStore {
    threads_dir: PathBuf,
    delegates_dir: PathBuf,
    permission_ceilings_dir: PathBuf,
    max_thread_log_bytes: u64,
    #[cfg(test)]
    fail_metadata_write: bool,
    clear_events_dir: PathBuf,
    restart_runs_dir: PathBuf,
    context_policy_path: PathBuf,
}

impl ThreadStore {
    /// Open (and initialize if needed) the store under `<state_dir>/sessions`.
    /// Fails closed if any directory in the path is a symlink or NTFS reparse point.
    pub fn open(state_dir: &Path) -> Result<Self, StoreError> {
        verify_dir_no_reparse(state_dir)?;
        let sessions = state_dir.join(SESSIONS_DIR);
        let threads_dir = sessions.join(THREADS_DIR);
        let delegates_dir = sessions.join(DELEGATES_DIR);
        let permission_ceilings_dir = sessions.join("permission-ceilings");
        let clear_events_dir = sessions.join(CLEAR_EVENTS_DIR);
        ensure_dir_no_reparse(&threads_dir)?;
        ensure_dir_no_reparse(&delegates_dir)?;
        ensure_dir_no_reparse(&permission_ceilings_dir)?;
        ensure_dir_no_reparse(&clear_events_dir)?;
        let store = Self {
            threads_dir,
            delegates_dir,
            permission_ceilings_dir,
            max_thread_log_bytes: MAX_THREAD_LOG_BYTES,
            #[cfg(test)]
            fail_metadata_write: false,
            clear_events_dir,
            restart_runs_dir: sessions.join("restart-runs"),
            context_policy_path: sessions.join("context-policy.json"),
        };
        store.ensure_main_console()?;
        Ok(store)
    }

    /// Idempotently guarantee the permanent Main Console thread exists.
    pub fn ensure_main_console(&self) -> Result<ThreadRecord, StoreError> {
        let _guard = self.thread_lock()?;
        self.ensure_main_console_locked(Utc::now())
    }

    fn ensure_main_console_locked(&self, now: DateTime<Utc>) -> Result<ThreadRecord, StoreError> {
        let path = self.thread_path(MAIN_CONSOLE_THREAD_ID)?;
        if crate::storage::regular_exists_no_follow(&path)? {
            return self.load_thread(MAIN_CONSOLE_THREAD_ID, &path);
        }
        verify_dir_no_reparse(&self.clear_events_dir)?;
        let stamp = now.to_rfc3339();
        let record = ThreadRecord {
            id: MAIN_CONSOLE_THREAD_ID.to_owned(),
            title: MAIN_CONSOLE_THREAD_TITLE.to_owned(),
            provider: MAIN_CONSOLE_PROVIDER.to_owned(),
            model: MAIN_CONSOLE_MODEL.to_owned(),
            created_at: stamp.clone(),
            updated_at: stamp,
            messages: Vec::new(),
            clear_events: Vec::new(),
            project_id: None,
            role: Some(MAIN_CONSOLE_ROLE.to_owned()),
            pinned: false,
            starred: false,
            archived: false,
        };
        self.initialize_log(&record)?;
        self.write_default_permission_ceiling(&record.id)?;
        Ok(record)
    }

    /// Reject removal (delete/archive) of the permanent Main Console thread.
    pub fn ensure_removable(id: &str) -> Result<(), StoreError> {
        if is_main_console_id(id) {
            return Err(StoreError::InvalidInput(
                "the Main Console thread is permanent and cannot be deleted or archived".into(),
            ));
        }
        Ok(())
    }

    const MAX_CONTEXT_POLICY_BYTES: usize = 16_384;

    pub fn context_policy(&self) -> Result<ContextPolicy, StoreError> {
        let bytes = match read(&self.context_policy_path, Self::MAX_CONTEXT_POLICY_BYTES) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(ContextPolicy::default());
            }
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                return Err(StoreError::Corrupt(err.to_string()));
            }
            Err(err) => return Err(err.into()),
        };
        let stored: StoredContextPolicy =
            parse_strict_record(&bytes, Self::MAX_CONTEXT_POLICY_BYTES)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported context_policy schema_version {}",
                stored.schema_version
            )));
        }
        stored
            .context_policy
            .validate()
            .map_err(|err| StoreError::Corrupt(err.into()))?;
        Ok(stored.context_policy)
    }

    pub fn set_context_policy(&self, policy: ContextPolicy) -> Result<ContextPolicy, StoreError> {
        policy
            .validate()
            .map_err(|err| StoreError::InvalidInput(err.into()))?;
        let envelope = StoredContextPolicy {
            schema_version: STORE_SCHEMA_VERSION,
            context_policy: policy,
        };
        let bytes = serde_json::to_vec(&envelope).map_err(io::Error::other)?;
        if bytes.len() > Self::MAX_CONTEXT_POLICY_BYTES {
            return Err(StoreError::InvalidInput(
                "context policy exceeds maximum serialized size".into(),
            ));
        }
        atomic(&self.context_policy_path, &bytes, None)?;
        Ok(envelope.context_policy)
    }

    pub fn threads_dir(&self) -> &Path {
        &self.threads_dir
    }

    pub fn delegates_dir(&self) -> &Path {
        &self.delegates_dir
    }

    pub fn clear_events_dir(&self) -> &Path {
        &self.clear_events_dir
    }

    fn thread_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.threads_dir.join(format!("{id}.json")))
    }

    fn preferences_path(&self, id: &str) -> PathBuf {
        self.threads_dir.join(format!("{id}.preferences"))
    }

    fn deleting_thread_path(&self, id: &str) -> PathBuf {
        self.threads_dir.join(format!("{id}.deleting"))
    }

    pub(crate) fn allows_limit_recovery(&self, id: &str, now_ms: i64) -> bool {
        self.read_preferences(id).is_ok_and(|prefs| {
            !prefs.settled_override && prefs.snoozed_until_ms.is_none_or(|until| until <= now_ms)
        })
    }

    fn read_preferences(&self, id: &str) -> Result<ThreadPreferences, StoreError> {
        const MAX_PREFERENCES_BYTES: usize = 4096;
        match read(&self.preferences_path(id), MAX_PREFERENCES_BYTES) {
            Ok(raw) => parse_strict_record(&raw, MAX_PREFERENCES_BYTES),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ThreadPreferences::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn permission_ceiling_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.permission_ceilings_dir.join(format!("{id}.json")))
    }

    fn delegate_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.delegates_dir.join(format!("{id}.json")))
    }

    fn messages_path(&self, id: &str) -> PathBuf {
        self.threads_dir.join(format!("{id}.messages.jsonl"))
    }

    fn clear_events_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.clear_events_dir.join(format!("{id}.json")))
    }

    // A clear's audit stays staged here until its log swap commits.
    fn pending_clear_events_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_id(id)?;
        Ok(self.clear_events_dir.join(format!("{id}.json.pending")))
    }

    // The pre-clear log is retained here until the clear's outcome is reconciled.
    fn pre_clear_log_path(&self, id: &str) -> PathBuf {
        self.threads_dir
            .join(format!("{id}.messages.jsonl.pre-clear"))
    }

    // Coordinate readers and writers across independently opened stores.
    fn thread_lock(&self) -> Result<File, StoreError> {
        let (file, _) = crate::storage::regular(
            &self.threads_dir.join(".threads.lock"),
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false),
        )?;
        file.lock()?;
        Ok(file)
    }

    fn serialize_clear_events(
        &self,
        thread_id: &str,
        clear_events: &[ThreadClearEvent],
    ) -> Result<Vec<u8>, StoreError> {
        let envelope = StoredClearEvents {
            schema_version: STORE_SCHEMA_VERSION,
            thread_id: thread_id.to_owned(),
            clear_events: clear_events.to_vec(),
        };
        let bytes = serde_json::to_vec(&envelope)
            .map_err(|e| StoreError::Io(io::Error::other(e.to_string())))?;
        if bytes.len() > MAX_CLEAR_EVENTS_FILE_BYTES {
            return Err(StoreError::InvalidInput(
                "clear events audit exceeds maximum storage size".into(),
            ));
        }
        Ok(bytes)
    }

    fn write_thread_metadata(&self, thread: &ThreadRecord) -> Result<(), StoreError> {
        #[cfg(test)]
        if self.fail_metadata_write {
            return Err(io::Error::other("injected metadata write failure").into());
        }
        let path = self.thread_path(&thread.id)?;
        atomic(&path, &Self::thread_metadata_bytes(thread)?, None)?;
        Ok(())
    }

    fn write_default_permission_ceiling(&self, id: &str) -> Result<(), StoreError> {
        let path = self.permission_ceiling_path(id)?;
        let bytes = serde_json::to_vec(&StoredPermissionCeiling {
            schema_version: STORE_SCHEMA_VERSION,
            permission_ceiling: "supervised".into(),
        })
        .map_err(io::Error::other)?;
        atomic(&path, &bytes, None)?;
        Ok(())
    }

    // Serialize metadata in the base on-disk format so rolled-back readers still parse it.
    fn thread_metadata_bytes(thread: &ThreadRecord) -> Result<Vec<u8>, StoreError> {
        let envelope = StoredThread {
            schema_version: STORE_SCHEMA_VERSION,
            thread: StoredThreadBody {
                id: thread.id.clone(),
                title: thread.title.clone(),
                provider: thread.provider.clone(),
                model: thread.model.clone(),
                created_at: thread.created_at.clone(),
                updated_at: thread.updated_at.clone(),
                messages: Vec::new(),
                project_id: thread.project_id.clone(),
                role: thread.role.clone(),
            },
            message_count: Some(thread.messages.len()),
        };
        Ok(serde_json::to_vec(&envelope).map_err(io::Error::other)?)
    }

    fn initialize_log(&self, thread: &ThreadRecord) -> Result<(), StoreError> {
        let mut bytes = Vec::new();
        for message in &thread.messages {
            serde_json::to_writer(&mut bytes, message).map_err(io::Error::other)?;
            bytes.push(b'\n');
        }
        self.check_log_append_size(bytes.len() as u64)?;
        let path = self.messages_path(&thread.id);
        crate::storage::regular_exists_no_follow(&path)?;
        atomic(&path, &bytes, None)?;
        self.write_thread_metadata(thread)
    }

    fn write_delegate(&self, delegate: &DelegateRun) -> Result<(), StoreError> {
        let path = self.delegate_path(&delegate.id)?;
        let envelope = StoredDelegate {
            schema_version: STORE_SCHEMA_VERSION,
            delegate: delegate.clone(),
        };
        let bytes = serde_json::to_vec(&envelope)
            .map_err(|e| StoreError::Io(io::Error::other(e.to_string())))?;
        if bytes.len() > MAX_DELEGATE_FILE_BYTES {
            return Err(StoreError::InvalidInput(
                "delegate record exceeds maximum storage size".into(),
            ));
        }
        atomic(&path, &bytes, None)?;
        Ok(())
    }

    fn read_clear_events(&self, expected_id: &str) -> Result<Vec<ThreadClearEvent>, StoreError> {
        let path = self.clear_events_path(expected_id)?;
        Ok(self
            .read_clear_events_file(expected_id, &path)?
            .unwrap_or_default())
    }

    fn read_clear_events_file(
        &self,
        expected_id: &str,
        path: &Path,
    ) -> Result<Option<Vec<ThreadClearEvent>>, StoreError> {
        let bytes = match read(path, MAX_CLEAR_EVENTS_FILE_BYTES) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                return Err(StoreError::Corrupt(e.to_string()));
            }
            Err(e) => return Err(StoreError::Io(e)),
        };
        let stored: StoredClearEvents = parse_strict_record(&bytes, MAX_CLEAR_EVENTS_FILE_BYTES)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported clear_events schema_version {}",
                stored.schema_version
            )));
        }
        if stored.thread_id != expected_id {
            return Err(StoreError::Corrupt(
                "clear_events thread_id does not match filename".into(),
            ));
        }
        if stored.clear_events.len() > MAX_CLEAR_EVENTS {
            return Err(StoreError::Corrupt(
                "clear_events count exceeds retention cap".into(),
            ));
        }
        for event in &stored.clear_events {
            validate_timestamp(&event.cleared_at)?;
            validate_id(&event.handoff_message_id)
                .map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        Ok(Some(stored.clear_events))
    }

    /// Settle a staged clear under the thread lock and return the published audit.
    ///
    /// A clear commits when the original log path switches to its handoff, so it
    /// committed exactly when the visible log starts with the staged handoff message.
    /// Only then is the staged audit published; otherwise it is discarded with no
    /// history event. The retained pre-clear log is dropped once the outcome is known.
    fn reconcile_clear(
        &self,
        thread: &ThreadRecord,
        message_count: Option<usize>,
    ) -> Result<Vec<ThreadClearEvent>, StoreError> {
        let pending_path = self.pending_clear_events_path(&thread.id)?;
        let Some(pending) = self.read_clear_events_file(&thread.id, &pending_path)? else {
            return self.read_clear_events(&thread.id);
        };
        let committed = match (pending.last(), thread.messages.first()) {
            (Some(event), Some(first)) => event.handoff_message_id == first.id,
            _ => false,
        };
        if committed {
            let bytes = self.serialize_clear_events(&thread.id, &pending)?;
            atomic(&self.clear_events_path(&thread.id)?, &bytes, None)?;
        } else if message_count.is_some_and(|count| count != thread.messages.len()) {
            // Restore the committed-count guard the staged clear lowered.
            if let Err(error) = self.write_thread_metadata(thread) {
                eprintln!(
                    "warning: failed to restore metadata for thread {}: {error}",
                    thread.id
                );
            }
        }
        crate::storage::remove_if_present(&self.pre_clear_log_path(&thread.id))?;
        crate::storage::remove_if_present(&pending_path)?;
        if committed {
            Ok(pending)
        } else {
            self.read_clear_events(&thread.id)
        }
    }

    // Keep the pre-clear log beside the original until the clear is reconciled.
    fn retain_pre_clear_log(&self, log: &Path, backup: &Path) -> io::Result<()> {
        crate::storage::remove_if_present(backup)?;
        if fs::hard_link(log, backup).is_ok() {
            return Ok(());
        }
        // Fall back to a durable copy where hard links are unsupported.
        crate::storage::atomic_with(backup, None, |out| {
            let (mut src, _) = crate::storage::regular(log, OpenOptions::new().read(true))?;
            io::copy(&mut src, out).map(|_| ())
        })
    }

    fn read_thread_file(&self, expected_id: &str, path: &Path) -> Result<StoredThread, StoreError> {
        let bytes = read(path, MAX_THREAD_FILE_BYTES).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NotFound(format!("thread {expected_id}")),
            io::ErrorKind::InvalidData => StoreError::Corrupt(e.to_string()),
            _ => StoreError::Io(e),
        })?;
        let stored: StoredThread = parse_strict_record(&bytes, MAX_THREAD_FILE_BYTES)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported thread schema_version {}",
                stored.schema_version
            )));
        }
        let body = &stored.thread;
        validate_id(&body.id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if body.id != expected_id {
            return Err(StoreError::Corrupt(
                "thread id does not match filename".into(),
            ));
        }
        validate_timestamp(&body.created_at)?;
        validate_timestamp(&body.updated_at)?;
        if let Some(project_id) = body.project_id.as_deref() {
            validate_project_id(project_id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        if let Some(role) = body.role.as_deref() {
            validate_thread_role(role).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        if stored.message_count.is_some() && !body.messages.is_empty() {
            return Err(StoreError::Corrupt(
                "metadata contains inline messages".into(),
            ));
        }
        for message in &body.messages {
            Self::validate_stored_message(message)?;
        }
        Ok(stored)
    }

    fn validate_stored_message(message: &ThreadMessage) -> Result<(), StoreError> {
        validate_id(&message.id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        validate_role(&message.role).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if let Some(reason) = message.finish_reason.as_deref() {
            validate_finish_reason(reason).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        if let Some(kind) = message.kind.as_deref() {
            validate_output_kind(kind).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        if let Some(metadata) = message.metadata.as_ref() {
            validate_message_metadata(metadata).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        }
        validate_timestamp(&message.created_at)
    }

    fn check_log_append_size(&self, bytes: u64) -> Result<(), StoreError> {
        if bytes > self.max_thread_log_bytes {
            return Err(StoreError::InvalidInput(
                "message log exceeds storage limit".into(),
            ));
        }
        Ok(())
    }

    fn open_message_log(
        &self,
        path: &Path,
        options: &mut OpenOptions,
    ) -> Result<(File, fs::Metadata), StoreError> {
        crate::storage::regular(path, options).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::Corrupt("message log missing".into()),
            _ => StoreError::Io(e),
        })
    }

    fn read_message_log(
        &self,
        file: &File,
        thread: &mut ThreadRecord,
        message_count: usize,
    ) -> Result<u64, StoreError> {
        if file.metadata()?.len() > self.max_thread_log_bytes {
            return Err(StoreError::Corrupt(
                "message log exceeds storage limit".into(),
            ));
        }
        let mut reader = BufReader::new(file.take(self.max_thread_log_bytes.saturating_add(1)));
        let mut line = Vec::new();
        let mut ids = HashSet::new();
        let mut complete_bytes = 0;
        loop {
            line.clear();
            // A legacy message can occupy almost the entire old record.
            (&mut reader)
                .take(MAX_THREAD_FILE_BYTES as u64 + 1)
                .read_until(b'\n', &mut line)?;
            if complete_bytes + line.len() as u64 > self.max_thread_log_bytes {
                return Err(StoreError::Corrupt(
                    "message log exceeds storage limit".into(),
                ));
            }
            if line.len() > MAX_THREAD_FILE_BYTES {
                return Err(StoreError::Corrupt(
                    "message log line exceeds storage limit".into(),
                ));
            }
            if line.last() != Some(&b'\n') {
                break;
            }
            let message = parse_strict_record::<ThreadMessage>(&line, MAX_THREAD_FILE_BYTES)
                .and_then(|message| {
                    Self::validate_stored_message(&message)?;
                    if !ids.insert(message.id.clone()) {
                        return Err(StoreError::Corrupt("duplicate message id in log".into()));
                    }
                    Ok(message)
                });
            let message = match message {
                Ok(message) => message,
                Err(error) => {
                    if thread.messages.len() < message_count || !reader.fill_buf()?.is_empty() {
                        return Err(error);
                    }
                    eprintln!(
                        "warning: ignoring invalid final message in thread {}: {error}",
                        thread.id
                    );
                    break;
                }
            };
            complete_bytes += line.len() as u64;
            thread.messages.push(message);
        }
        if thread.messages.len() < message_count {
            return Err(StoreError::Corrupt(
                "message log is missing committed entries".into(),
            ));
        }
        if thread.messages.len() > message_count {
            // The last complete append survived a crash before metadata replacement.
            thread
                .updated_at
                .clone_from(&thread.messages.last().unwrap().created_at);
        }
        Ok(complete_bytes)
    }

    // Read metadata only; callers load the log and reconcile clear events under the lock.
    fn read_thread_record(
        &self,
        id: &str,
        path: &Path,
    ) -> Result<(ThreadRecord, Option<usize>), StoreError> {
        let StoredThread {
            thread: body,
            message_count,
            ..
        } = self.read_thread_file(id, path)?;
        let preferences = self.read_preferences(id)?;
        let thread = ThreadRecord {
            id: body.id,
            title: preferences.title.unwrap_or(body.title),
            provider: body.provider,
            model: body.model,
            created_at: body.created_at,
            updated_at: body.updated_at,
            messages: body.messages,
            clear_events: Vec::new(),
            project_id: body.project_id,
            role: body.role,
            pinned: preferences.pinned,
            starred: preferences.starred,
            archived: preferences.archived,
        };
        Ok((thread, message_count))
    }

    fn load_thread_state(
        &self,
        id: &str,
        path: &Path,
    ) -> Result<(ThreadRecord, Option<usize>), StoreError> {
        let (mut thread, message_count) = self.read_thread_record(id, path)?;
        if let Some(count) = message_count {
            let (log, _) =
                self.open_message_log(&self.messages_path(id), OpenOptions::new().read(true))?;
            self.read_message_log(&log, &mut thread, count)?;
        }
        thread.clear_events = self.reconcile_clear(&thread, message_count)?;
        Ok((thread, message_count))
    }

    fn load_thread(&self, id: &str, path: &Path) -> Result<ThreadRecord, StoreError> {
        self.load_thread_state(id, path).map(|(thread, _)| thread)
    }

    fn read_delegate_file(
        &self,
        expected_id: &str,
        path: &Path,
    ) -> Result<DelegateRun, StoreError> {
        let bytes = read(path, MAX_DELEGATE_FILE_BYTES).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NotFound(format!("delegate {expected_id}")),
            io::ErrorKind::InvalidData => StoreError::Corrupt(e.to_string()),
            _ => StoreError::Io(e),
        })?;
        let stored: StoredDelegate = parse_strict_record(&bytes, MAX_DELEGATE_FILE_BYTES)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported delegate schema_version {}",
                stored.schema_version
            )));
        }
        let delegate = stored.delegate;
        validate_id(&delegate.id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if delegate.id != expected_id {
            return Err(StoreError::Corrupt(
                "delegate id does not match filename".into(),
            ));
        }
        validate_id(&delegate.parent_thread_id).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        validate_timestamp(&delegate.updated_at)?;
        Ok(delegate)
    }

    /// Create and atomically persist a new thread.
    pub fn create_thread(
        &self,
        input: NewThread,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let _guard = self.thread_lock()?;
        self.create_thread_locked(input, None, Vec::new(), now)
    }

    pub(crate) fn import_handoff(
        &self,
        title: String,
        messages: Vec<ThreadMessage>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let _guard = self.thread_lock()?;
        self.create_thread_locked(
            NewThread {
                id: None,
                title,
                provider: MAIN_CONSOLE_PROVIDER.into(),
                model: MAIN_CONSOLE_MODEL.into(),
                project_id: None,
            },
            None,
            messages,
            now,
        )
    }

    fn create_thread_locked(
        &self,
        input: NewThread,
        role: Option<String>,
        messages: Vec<ThreadMessage>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let id = match input.id {
            Some(id) => {
                validate_id(&id)?;
                id
            }
            None => generate_id("thr")?,
        };
        let path = self.thread_path(&id)?;
        if crate::storage::regular_exists_no_follow(&path)? {
            return Err(StoreError::AlreadyExists(format!("thread {id}")));
        }
        self.finish_pending_delete(&id)?;
        let title = validate_title(&input.title)?;
        let provider = validate_thread_provider_name(&input.provider)?;
        validate_model(&input.model)?;
        if let Some(project_id) = input.project_id.as_deref() {
            validate_project_id(project_id)?;
        }
        verify_dir_no_reparse(&self.clear_events_dir)?;
        // Drop orphaned clear state left by an earlier thread with this ID.
        for orphan in [
            self.clear_events_path(&id)?,
            self.pending_clear_events_path(&id)?,
            self.pre_clear_log_path(&id),
            self.permission_ceiling_path(&id)?,
        ] {
            if crate::storage::regular_exists_no_follow(&orphan)? {
                crate::storage::remove_if_present(&orphan)?;
            }
        }
        let stamp = now.to_rfc3339();
        let record = ThreadRecord {
            id,
            title,
            provider,
            model: input.model,
            created_at: stamp.clone(),
            updated_at: stamp,
            messages,
            clear_events: Vec::new(),
            project_id: input.project_id,
            role,
            pinned: false,
            starred: false,
            archived: false,
        };
        self.initialize_log(&record)?;
        self.write_default_permission_ceiling(&record.id)?;
        Ok(record)
    }

    fn ensure_project_thread_locked(
        &self,
        project_id: &str,
        title: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        let id = canonical_project_thread_id(project_id)?;
        let path = self.thread_path(&id)?;
        if crate::storage::regular_exists_no_follow(&path)? {
            let existing = self.load_thread(&id, &path)?;
            if existing.project_id.as_deref() != Some(project_id) {
                return Err(StoreError::AlreadyExists(format!(
                    "thread {id} already exists for a different project"
                )));
            }
            return Ok(existing);
        }
        self.finish_pending_delete(&id)?;
        let resolved_title = match title {
            Some(raw) => validate_title(raw)?,
            None => format!("Project: {project_id}"),
        };
        verify_dir_no_reparse(&self.clear_events_dir)?;
        for orphan in [
            self.clear_events_path(&id)?,
            self.pending_clear_events_path(&id)?,
            self.pre_clear_log_path(&id),
            self.permission_ceiling_path(&id)?,
        ] {
            if crate::storage::regular_exists_no_follow(&orphan)? {
                crate::storage::remove_if_present(&orphan)?;
            }
        }
        let stamp = now.to_rfc3339();
        let record = ThreadRecord {
            id,
            title: resolved_title,
            provider: MAIN_ORCHESTRATOR_PROVIDER.to_owned(),
            model: PROJECT_FEED_MODEL.to_owned(),
            created_at: stamp.clone(),
            updated_at: stamp,
            messages: Vec::new(),
            clear_events: Vec::new(),
            project_id: Some(project_id.to_owned()),
            role: Some(PROJECT_FEED_ROLE.to_owned()),
            pinned: false,
            starred: false,
            archived: false,
        };
        self.initialize_log(&record)?;
        self.write_default_permission_ceiling(&record.id)?;
        Ok(record)
    }

    /// Idempotently find or create the single canonical output thread for `project_id`.
    ///
    /// Uses `role = "project_feed"` and `provider = "main_orchestrator"` so the single
    /// Main Orchestrator routes updates/results into project-associated threads without
    /// spawning per-project agents.
    pub fn ensure_project_thread(
        &self,
        project_id: &str,
        title: Option<&str>,
    ) -> Result<ThreadRecord, StoreError> {
        self.ensure_project_thread_at(project_id, title, Utc::now())
    }

    /// Deterministic-clock variant of [`Self::ensure_project_thread`].
    pub fn ensure_project_thread_at(
        &self,
        project_id: &str,
        title: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        validate_project_id(project_id)?;
        let _guard = self.thread_lock()?;
        self.ensure_project_thread_locked(project_id, title, now)
    }

    /// Filter persisted threads by `project_id`, sorted newest-updated first (ties by ID ascending).
    /// Fails closed if `project_id` is invalid or any persisted thread file is corrupt.
    pub fn list_by_project(
        &self,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        validate_project_id(project_id)?;
        let mut threads: Vec<ThreadRecord> = self
            .list_threads()?
            .into_iter()
            .filter(|thread| thread.project_id.as_deref() == Some(project_id))
            .collect();
        if let Some(max) = limit {
            threads.truncate(max);
        }
        Ok(threads)
    }

    /// Atomically append a project-scoped output entry from the Main Orchestrator into
    /// the canonical output thread for `project_id` (creating the thread if needed).
    pub fn append_project_output(
        &self,
        project_id: &str,
        kind: &str,
        content: &str,
        metadata: Option<serde_json::Value>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        self.append_project_output_at(project_id, kind, content, metadata, Utc::now())
    }

    /// Deterministic-clock variant of [`Self::append_project_output`].
    pub fn append_project_output_at(
        &self,
        project_id: &str,
        kind: &str,
        content: &str,
        metadata: Option<serde_json::Value>,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        validate_project_id(project_id)?;
        validate_output_kind(kind)?;
        if content.is_empty() || content.len() > MAX_MESSAGE_CONTENT_BYTES {
            return Err(StoreError::InvalidInput(
                "message content must be 1..=131072 bytes".into(),
            ));
        }
        if let Some(ref meta) = metadata {
            validate_message_metadata(meta)?;
        }
        let msg_id = generate_id("msg")?;
        let _guard = self.thread_lock()?;
        let thread = self.ensure_project_thread_locked(project_id, None, now)?;
        self.append_message_locked(
            &thread.id,
            msg_id,
            "assistant".to_owned(),
            content.to_owned(),
            None,
            false,
            Some(kind.to_owned()),
            metadata,
            now,
        )
    }

    /// Read the server-owned permission ceiling for an existing parent thread.
    /// Missing or malformed state is an error so delegation fails closed.
    pub fn permission_ceiling(&self, id: &str) -> Result<String, StoreError> {
        let _ = self.get_thread(id)?;
        let path = self.permission_ceiling_path(id)?;
        let bytes = read(&path, 64 * 1024).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => {
                StoreError::Corrupt("parent permission ceiling is missing".into())
            }
            io::ErrorKind::InvalidData => StoreError::Corrupt(error.to_string()),
            _ => StoreError::Io(error),
        })?;
        let stored: StoredPermissionCeiling = parse_strict_record(&bytes, 64 * 1024)?;
        if stored.schema_version != STORE_SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "unsupported permission ceiling schema_version {}",
                stored.schema_version
            )));
        }
        Ok(stored.permission_ceiling)
    }

    /// Fetch one persisted thread by ID. Fails closed on malformed JSON or unsafe IDs.
    pub fn get_thread(&self, id: &str) -> Result<ThreadRecord, StoreError> {
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        self.load_thread(id, &path)
    }

    /// Fetch a bounded page of messages from the tail of a thread by seeking backward from EOF
    /// in [`TAIL_SEEK_CHUNK_BYTES`] chunks instead of parsing the entire JSONL log (`#48522`, `#48472`, `#48483`).
    ///
    /// When `before_id` is `None`, reads the newest page fitting within `max_bytes`.
    /// When `before_id` is `Some(cursor_id)`, returns the newest page of messages strictly older
    /// than `cursor_id`, failing with [`StoreError::NotFound`] if `cursor_id` is not present.
    pub fn get_thread_tail_page(
        &self,
        id: &str,
        max_bytes: usize,
        before_id: Option<&str>,
    ) -> Result<ThreadTailPage, StoreError> {
        if max_bytes < MIN_TAIL_PAGE_MAX_BYTES {
            return Err(StoreError::InvalidInput(
                "max_bytes must be at least 1".into(),
            ));
        }
        if let Some(cursor_id) = before_id {
            validate_id(cursor_id)?;
        }
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;

        // Pending clear reconciliation requires inspecting the log head, so fall back to full load.
        let pending_clear_path = self.pending_clear_events_path(id)?;
        if crate::storage::regular_exists_no_follow(&pending_clear_path)? {
            let (thread, _) = self.load_thread_state(id, &path)?;
            let log_len = fs::metadata(self.messages_path(id))
                .map(|m| m.len())
                .unwrap_or(0);
            return Self::slice_messages_tail_page(thread, max_bytes, before_id, log_len);
        }

        let (mut thread, message_count) = self.read_thread_record(id, &path)?;
        let Some(committed_count) = message_count else {
            // Legacy inline thread format: messages already loaded from metadata JSON.
            thread.clear_events = self.read_clear_events(id)?;
            return Self::slice_messages_tail_page(thread, max_bytes, before_id, 0);
        };

        let (mut log, _) =
            self.open_message_log(&self.messages_path(id), OpenOptions::new().read(true))?;
        match self.read_message_log_tail_page(
            &mut log,
            &mut thread,
            committed_count,
            max_bytes,
            before_id,
        )? {
            TailScanOutcome::Page {
                has_more,
                page_bytes,
                bytes_scanned,
            } => {
                thread.clear_events = self.read_clear_events(id)?;
                let oldest_message_id = thread.messages.first().map(|m| m.id.clone());
                Ok(ThreadTailPage {
                    thread,
                    has_more,
                    oldest_message_id,
                    page_bytes,
                    bytes_scanned,
                })
            }
            TailScanOutcome::NeedsFullRecovery => {
                let (full_thread, _) = self.load_thread_state(id, &path)?;
                let log_len = log.metadata().map(|m| m.len()).unwrap_or(0);
                Self::slice_messages_tail_page(full_thread, max_bytes, before_id, log_len)
            }
        }
    }

    fn slice_messages_tail_page(
        mut thread: ThreadRecord,
        max_bytes: usize,
        before_id: Option<&str>,
        bytes_scanned: u64,
    ) -> Result<ThreadTailPage, StoreError> {
        let end = match before_id {
            Some(target_id) => thread
                .messages
                .iter()
                .position(|message| message.id == target_id)
                .ok_or_else(|| StoreError::NotFound(format!("message {target_id}")))?,
            None => thread.messages.len(),
        };
        let mut start = end;
        let mut page_bytes = 0usize;
        while start > 0 {
            let message = &thread.messages[start - 1];
            let msg_bytes = serde_json::to_vec(message)
                .map_err(io::Error::other)?
                .len();
            if page_bytes.saturating_add(msg_bytes) > max_bytes {
                break;
            }
            page_bytes += msg_bytes;
            start -= 1;
        }
        if start == end && end > 0 {
            return Err(StoreError::InvalidInput(
                "thread message exceeds max_bytes page limit".into(),
            ));
        }
        let has_more = start > 0;
        thread.messages = thread.messages[start..end].to_vec();
        let oldest_message_id = thread.messages.first().map(|m| m.id.clone());
        Ok(ThreadTailPage {
            thread,
            has_more,
            oldest_message_id,
            page_bytes,
            bytes_scanned,
        })
    }

    fn read_message_log_tail_page(
        &self,
        file: &mut File,
        thread: &mut ThreadRecord,
        committed_count: usize,
        max_bytes: usize,
        before_id: Option<&str>,
    ) -> Result<TailScanOutcome, StoreError> {
        let file_len = file.metadata()?.len();
        if file_len > self.max_thread_log_bytes {
            return Err(StoreError::Corrupt(
                "message log exceeds storage limit".into(),
            ));
        }
        if file_len == 0 {
            if committed_count > 0 {
                return Err(StoreError::Corrupt(
                    "message log is missing committed entries".into(),
                ));
            }
            if let Some(target_id) = before_id {
                return Err(StoreError::NotFound(format!("message {target_id}")));
            }
            return Ok(TailScanOutcome::Page {
                has_more: false,
                page_bytes: 0,
                bytes_scanned: 0,
            });
        }

        let mut scan = ReverseTailScanState::new(max_bytes, before_id);
        let mut pos = file_len;
        let mut bytes_scanned = 0u64;
        let mut seen_trailing_newline = false;
        let mut discarded_trailing_bytes = 0usize;
        let mut pending_line_before_newline = false;
        let mut carry_chunks: Vec<Vec<u8>> = Vec::new();
        let mut carry_len = 0usize;
        let mut chunk_buf = vec![0u8; TAIL_SEEK_CHUNK_BYTES];

        while pos > 0 && !scan.stop_early {
            let chunk_len = pos.min(TAIL_SEEK_CHUNK_BYTES as u64) as usize;
            let chunk_start = pos - chunk_len as u64;
            file.seek(SeekFrom::Start(chunk_start))?;
            file.read_exact(&mut chunk_buf[..chunk_len])?;
            bytes_scanned += chunk_len as u64;
            pos = chunk_start;

            let chunk = &chunk_buf[..chunk_len];
            let mut end = chunk_len;

            for idx in (0..chunk_len).rev() {
                if chunk[idx] != b'\n' {
                    continue;
                }
                let segment = &chunk[idx + 1..end];
                if !seen_trailing_newline {
                    discarded_trailing_bytes =
                        discarded_trailing_bytes.saturating_add(segment.len());
                    if discarded_trailing_bytes > MAX_THREAD_FILE_BYTES {
                        return Err(StoreError::Corrupt(
                            "message log line exceeds storage limit".into(),
                        ));
                    }
                    seen_trailing_newline = true;
                    pending_line_before_newline = true;
                    end = idx;
                    continue;
                }

                let line_len = segment.len().saturating_add(carry_len);
                if line_len + NEWLINE_BYTE_LEN > MAX_THREAD_FILE_BYTES {
                    return Err(StoreError::Corrupt(
                        "message log line exceeds storage limit".into(),
                    ));
                }
                let assembled: Vec<u8>;
                let raw_line: &[u8] = if carry_chunks.is_empty() {
                    segment
                } else {
                    let mut buf = Vec::with_capacity(line_len);
                    buf.extend_from_slice(segment);
                    for part in carry_chunks.iter().rev() {
                        buf.extend_from_slice(part);
                    }
                    carry_chunks.clear();
                    carry_len = 0;
                    assembled = buf;
                    &assembled
                };
                pending_line_before_newline = true;
                end = idx;

                if scan.ingest_line(raw_line)? == TailLineControl::NeedsFullRecovery {
                    return Ok(TailScanOutcome::NeedsFullRecovery);
                }
                if scan.stop_early {
                    break;
                }
            }

            if scan.stop_early {
                break;
            }

            let prefix = &chunk[..end];
            if !seen_trailing_newline {
                discarded_trailing_bytes = discarded_trailing_bytes.saturating_add(prefix.len());
                if discarded_trailing_bytes > MAX_THREAD_FILE_BYTES {
                    return Err(StoreError::Corrupt(
                        "message log line exceeds storage limit".into(),
                    ));
                }
            } else if !prefix.is_empty() {
                carry_len = carry_len.saturating_add(prefix.len());
                if carry_len + NEWLINE_BYTE_LEN > MAX_THREAD_FILE_BYTES {
                    return Err(StoreError::Corrupt(
                        "message log line exceeds storage limit".into(),
                    ));
                }
                carry_chunks.push(prefix.to_vec());
            }
        }

        if !scan.stop_early && pending_line_before_newline {
            let mut first_line = Vec::with_capacity(carry_len);
            for part in carry_chunks.iter().rev() {
                first_line.extend_from_slice(part);
            }
            if scan.ingest_line(&first_line)? == TailLineControl::NeedsFullRecovery {
                return Ok(TailScanOutcome::NeedsFullRecovery);
            }
        }

        if !scan.stop_early {
            if scan.total_valid_lines_seen < committed_count {
                return Err(StoreError::Corrupt(
                    "message log is missing committed entries".into(),
                ));
            }
            if !scan.cursor_found
                && let Some(target_id) = before_id
            {
                return Err(StoreError::NotFound(format!("message {target_id}")));
            }
        }

        scan.collected.reverse();
        thread.messages = scan.collected;
        if let Some(newest_ts) = scan.newest_created_at
            && let (Ok(newest_dt), Ok(meta_dt)) = (
                DateTime::parse_from_rfc3339(&newest_ts),
                DateTime::parse_from_rfc3339(&thread.updated_at),
            )
            && newest_dt > meta_dt
        {
            thread.updated_at = newest_ts;
        }

        Ok(TailScanOutcome::Page {
            has_more: scan.has_more,
            page_bytes: scan.page_bytes,
            bytes_scanned,
        })
    }

    /// List all persisted threads, sorted newest-updated first (ties broken by ID ascending).
    /// Fails closed if any persisted thread file is malformed or has an unsupported schema version.
    pub fn list_threads(&self) -> Result<Vec<ThreadRecord>, StoreError> {
        let _guard = self.thread_lock()?;
        // Self-heal: the Main Console must always exist, even if its file was removed.
        self.ensure_main_console_locked(Utc::now())?;
        let mut threads = Vec::new();
        for entry in fs::read_dir(&self.threads_dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return Err(StoreError::Corrupt("non-UTF-8 thread filename".into()));
            };
            // Ignore in-flight atomic staging files.
            if name.starts_with(".fw-") && name.ends_with(".tmp") {
                continue;
            }
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            validate_id(stem).map_err(|e| StoreError::Corrupt(e.to_string()))?;
            threads.push(self.load_thread(stem, &path)?);
        }
        // Main Console always sorts first; the rest are newest-updated first.
        threads.sort_by(|a, b| {
            is_main_console(b)
                .cmp(&is_main_console(a))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(threads)
    }

    /// Atomically update organization metadata without rewriting the transcript.
    pub fn patch_thread(&self, id: &str, patch: ThreadPatch) -> Result<ThreadRecord, StoreError> {
        if patch.archived == Some(true) {
            Self::ensure_removable(id)?;
        }
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        let (mut thread, _) = self.read_thread_record(id, &path)?;
        let mut preferences = self.read_preferences(id)?;
        if patch.title.is_none() && patch.pinned.is_none() && patch.starred.is_none() && patch.archived.is_none() {
            return Err(StoreError::InvalidInput("at least one thread field is required".into()));
        }
        if let Some(title) = patch.title {
            thread.title = validate_title(&title)?;
            preferences.title = Some(thread.title.clone());
        }
        preferences.pinned = patch.pinned.unwrap_or(preferences.pinned);
        preferences.starred = patch.starred.unwrap_or(preferences.starred);
        preferences.archived = patch.archived.unwrap_or(preferences.archived);
        let bytes = serde_json::to_vec(&preferences).map_err(io::Error::other)?;
        atomic(&self.preferences_path(id), &bytes, None)?;
        thread.pinned = preferences.pinned;
        thread.starred = preferences.starred;
        thread.archived = preferences.archived;
        thread.messages.clear();
        Ok(thread)
    }

    /// Remove one thread and its transcript under the same lock used by append and clear.
    /// Rename metadata first so a failed or interrupted cleanup cannot expose a partial record.
    pub fn delete_thread(&self, id: &str) -> Result<(), StoreError> {
        Self::ensure_removable(id)?;
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        let deleting = self.deleting_thread_path(id);
        if !crate::storage::regular_exists_no_follow(&deleting)? {
            if !crate::storage::regular_exists_no_follow(&path)? {
                return Err(StoreError::NotFound(format!("thread {id}")));
            }
            if self.list_delegates()?.iter().any(|run| {
                run.parent_thread_id == id && !run.state.is_terminal()
            }) {
                return Err(StoreError::AlreadyExists("thread has active delegates".into()));
            }
            fs::rename(path, &deleting)?;
        }
        self.finish_pending_delete(id)
    }

    fn finish_pending_delete(&self, id: &str) -> Result<(), StoreError> {
        let deleting = self.deleting_thread_path(id);
        if crate::storage::regular_exists_no_follow(&deleting)? {
            for path in [
                self.messages_path(id),
                self.clear_events_path(id)?,
                self.pending_clear_events_path(id)?,
                self.pre_clear_log_path(id),
                self.permission_ceiling_path(id)?,
                self.preferences_path(id),
                deleting,
            ] {
                crate::storage::remove_if_present(&path)?;
            }
        }
        Ok(())
    }

    /// Append a message to an existing thread. Syncing the log commits the message.
    /// If metadata replacement fails afterward, readers recover the message from the log.
    pub fn append_message(
        &self,
        thread_id: &str,
        input: NewMessage,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        validate_role(&input.role)?;
        if let Some(reason) = input.finish_reason.as_deref() {
            validate_finish_reason(reason)?;
        }
        if input.content.is_empty() || input.content.len() > MAX_MESSAGE_CONTENT_BYTES {
            return Err(StoreError::InvalidInput(
                "message content must be 1..=131072 bytes".into(),
            ));
        }
        let msg_id = match input.id {
            Some(id) => {
                validate_id(&id)?;
                id
            }
            None => generate_id("msg")?,
        };
        let _guard = self.thread_lock()?;
        self.append_message_locked(
            thread_id,
            msg_id,
            input.role,
            input.content,
            input.finish_reason,
            input.partial,
            None,
            None,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_message_locked(
        &self,
        thread_id: &str,
        msg_id: String,
        role: String,
        content: String,
        finish_reason: Option<String>,
        partial: bool,
        kind: Option<String>,
        metadata: Option<serde_json::Value>,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), StoreError> {
        let path = self.thread_path(thread_id)?;
        let (mut thread, message_count) = self.read_thread_record(thread_id, &path)?;
        let count = match message_count {
            Some(count) => count,
            None => {
                let mut ids = HashSet::new();
                for message in &thread.messages {
                    if message.id == msg_id {
                        return Err(StoreError::AlreadyExists(format!("message {msg_id}")));
                    }
                    if !ids.insert(&message.id) {
                        return Err(StoreError::Corrupt("duplicate legacy message id".into()));
                    }
                }
                self.initialize_log(&thread)?;
                let count = thread.messages.len();
                thread.messages.clear();
                count
            }
        };
        let (mut log, meta) = self.open_message_log(
            &self.messages_path(thread_id),
            OpenOptions::new().read(true).write(true),
        )?;
        let complete_bytes = self.read_message_log(&log, &mut thread, count)?;
        thread.clear_events = self.reconcile_clear(&thread, Some(count))?;
        if thread.messages.iter().any(|m| m.id == msg_id) {
            return Err(StoreError::AlreadyExists(format!("message {msg_id}")));
        }
        let stamp = now.to_rfc3339();
        let partial = partial
            || matches!(
                finish_reason.as_deref(),
                Some("length" | "max_tokens")
            );
        let message = ThreadMessage {
            id: msg_id,
            role,
            content,
            created_at: stamp.clone(),
            finish_reason,
            partial,
            kind,
            metadata,
        };
        let mut line = serde_json::to_vec(&message).map_err(io::Error::other)?;
        line.push(b'\n');
        self.check_log_append_size(complete_bytes + line.len() as u64)?;
        if meta.len() != complete_bytes {
            log.set_len(complete_bytes)?;
        }
        log.seek(SeekFrom::Start(complete_bytes))?;
        if let Err(error) = log.write_all(&line).and_then(|()| log.sync_all()) {
            if let Err(rollback_error) = log.set_len(complete_bytes).and_then(|()| log.sync_all()) {
                eprintln!(
                    "warning: failed to roll back message log for thread {thread_id}: {rollback_error}"
                );
            }
            return Err(error.into());
        }
        thread.messages.push(message.clone());
        thread.updated_at = stamp;
        if let Err(error) = self.write_thread_metadata(&thread) {
            eprintln!("warning: failed to update metadata for thread {thread_id}: {error}");
        }
        Ok((message, thread))
    }

    /// Replace the history with a handoff message and record a bounded clear audit.
    /// The caller supplies the tail ID of the history it summarized.
    ///
    /// Files stay in the base on-disk format: the handoff is swapped onto the
    /// original log path, and the audit is staged until that swap commits.
    pub fn clear_with_handoff(
        &self,
        thread_id: &str,
        expected_last_message_id: &str,
        summary: &str,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, StoreError> {
        self.clear_with_handoff_with_writer(
            thread_id,
            expected_last_message_id,
            summary,
            now,
            |path, bytes| atomic(path, bytes, None),
        )
    }

    /// Persist order, each step through `write_file`:
    /// 1. stage the audit beside the published one (never part of history);
    /// 2. retain the pre-clear log, then lower the metadata count to 1, which the
    ///    old log still satisfies, so readers keep seeing the old history;
    /// 3. commit by atomically replacing the original log with the handoff;
    /// 4. publish the staged audit.
    ///
    /// An error in step 3 is ambiguous (the rename may have landed), so both logs
    /// and the staged audit are kept and [`Self::reconcile_clear`] settles the
    /// outcome under the thread lock on the next access.
    fn clear_with_handoff_with_writer<F>(
        &self,
        thread_id: &str,
        expected_last_message_id: &str,
        summary: &str,
        now: DateTime<Utc>,
        mut write_file: F,
    ) -> Result<ThreadRecord, StoreError>
    where
        F: FnMut(&Path, &[u8]) -> io::Result<()>,
    {
        validate_id(expected_last_message_id)?;
        let thread_path = self.thread_path(thread_id)?;
        let audit_path = self.clear_events_path(thread_id)?;
        let pending_path = self.pending_clear_events_path(thread_id)?;
        let summary = sanitize_handoff(summary)?;
        let _lock = self.thread_lock()?;
        let (mut thread, message_count) = self.load_thread_state(thread_id, &thread_path)?;
        if thread.messages.last().map(|message| message.id.as_str())
            != Some(expected_last_message_id)
        {
            return Err(StoreError::HistoryChanged);
        }
        if message_count.is_none() {
            // Move legacy inline history into the log so every intermediate state stays readable.
            self.initialize_log(&thread)?;
        }
        let original = thread.clone();
        let id = generate_id("msg")?;
        let stamp = now.to_rfc3339();
        thread.clear_events.push(ThreadClearEvent {
            cleared_at: stamp.clone(),
            cleared_count: thread.messages.len(),
            handoff_message_id: id.clone(),
        });
        if thread.clear_events.len() > MAX_CLEAR_EVENTS {
            let excess = thread.clear_events.len() - MAX_CLEAR_EVENTS;
            thread.clear_events.drain(..excess);
        }
        thread.messages = vec![ThreadMessage {
            id,
            role: "assistant".into(),
            content: summary,
            created_at: stamp.clone(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: None,
        }];
        thread.updated_at = stamp;
        let mut messages_bytes = Vec::new();
        for message in &thread.messages {
            serde_json::to_writer(&mut messages_bytes, message).map_err(io::Error::other)?;
            messages_bytes.push(b'\n');
        }
        self.check_log_append_size(messages_bytes.len() as u64)?;
        let thread_bytes = Self::thread_metadata_bytes(&thread)?;
        let audit_bytes = self.serialize_clear_events(&thread.id, &thread.clear_events)?;
        let messages_path = self.messages_path(&thread.id);
        let backup_path = self.pre_clear_log_path(&thread.id);
        let discard_staged = || {
            let _ = crate::storage::remove_if_present(&backup_path);
            let _ = crate::storage::remove_if_present(&pending_path);
        };

        if let Err(err) = write_file(&pending_path, &audit_bytes) {
            discard_staged();
            return Err(err.into());
        }
        if let Err(err) = self.retain_pre_clear_log(&messages_path, &backup_path) {
            discard_staged();
            return Err(err.into());
        }
        if let Err(err) = write_file(&thread_path, &thread_bytes) {
            // The log is untouched, so the original metadata is safe to restore.
            if let Err(restore) = self.write_thread_metadata(&original) {
                eprintln!("warning: failed to restore metadata for thread {thread_id}: {restore}");
            }
            discard_staged();
            return Err(err.into());
        }
        write_file(&messages_path, &messages_bytes)?;
        if let Err(err) = write_file(&audit_path, &audit_bytes) {
            eprintln!("warning: deferred clear audit publish for thread {thread_id}: {err}");
            return Ok(thread);
        }
        discard_staged();
        Ok(thread)
    }

    /// Create and atomically persist a new delegate run in [`DelegateState::Starting`].
    /// Verifies that `parent_thread_id` exists in this store.
    pub fn create_delegate(
        &self,
        input: NewDelegate,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        // Parent thread must exist and be readable.
        let parent_path = self.thread_path(&input.parent_thread_id)?;
        let _guard = self.thread_lock()?;
        let _ = self.load_thread(&input.parent_thread_id, &parent_path)?;
        let id = match input.id {
            Some(id) => {
                validate_id(&id)?;
                id
            }
            None => generate_id("del")?,
        };
        let path = self.delegate_path(&id)?;
        if crate::storage::regular_exists_no_follow(&path)? {
            return Err(StoreError::AlreadyExists(format!("delegate {id}")));
        }
        let provider = match input.provider.as_str() {
            "qwen4" | "colab" => input.provider,
            _ => validate_provider_name(&input.provider)?,
        };
        validate_model(&input.model)?;
        let worktree = validate_worktree(input.worktree)?;
        let record = DelegateRun {
            id,
            parent_thread_id: input.parent_thread_id,
            provider,
            model: input.model,
            worktree,
            state: DelegateState::Starting,
            restart_continuation: None,
            summary: None,
            updated_at: now.to_rfc3339(),
        };
        self.write_delegate(&record)?;
        Ok(record)
    }

    /// Fetch one persisted delegate run by ID. Fails closed on malformed JSON or unsafe IDs.
    pub fn get_delegate(&self, id: &str) -> Result<DelegateRun, StoreError> {
        let path = self.delegate_path(id)?;
        self.read_delegate_file(id, &path)
    }

    /// List all persisted delegate runs, sorted newest-updated first.
    pub fn list_delegates(&self) -> Result<Vec<DelegateRun>, StoreError> {
        verify_dir_no_reparse(&self.delegates_dir)?;
        let mut runs = Vec::new();
        for entry in fs::read_dir(&self.delegates_dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return Err(StoreError::Corrupt("non-UTF-8 delegate filename".into()));
            };
            if name.starts_with(".fw-") && name.ends_with(".tmp") {
                continue;
            }
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            validate_id(stem).map_err(|e| StoreError::Corrupt(e.to_string()))?;
            runs.push(self.read_delegate_file(stem, &path)?);
        }
        runs.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(runs)
    }

    /// Transition an existing delegate run to a new [`DelegateState`] and persist atomically.
    pub fn transition_delegate(
        &self,
        id: &str,
        next: DelegateState,
        summary: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, StoreError> {
        if let Some(ref s) = summary
            && s.len() > MAX_SUMMARY_BYTES
        {
            return Err(StoreError::InvalidInput(
                "summary exceeds maximum size".into(),
            ));
        }
        let mut run = self.get_delegate(id)?;
        if !run.state.can_transition_to(next) {
            return Err(StoreError::InvalidTransition {
                from: run.state,
                to: next,
            });
        }
        run.state = next;
        if summary.is_some() {
            run.summary = summary;
        }
        run.updated_at = now.to_rfc3339();
        self.write_delegate(&run)?;
        Ok(run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::{RedirectFixture, temp_root};

    #[test]
    fn submission_dedup_is_thread_scoped_with_an_exact_ttl() {
        let mut dedup = SubmissionDeduplicator::default();
        let now = Instant::now();
        let ttl = Duration::from_secs(REQUEST_ID_DEDUP_TTL_SECS);
        assert!(!dedup.contains("thread-a", "req", now));
        dedup.record_accepted("thread-a", "req", now);
        assert!(!dedup.contains("thread-b", "req", now));
        assert!(dedup.contains("thread-a", "req", now + ttl - Duration::from_nanos(1)));
        assert!(!dedup.contains("thread-a", "req", now + ttl));
        assert!(dedup.accepted.is_empty());
    }

    #[test]
    fn submission_dedup_evicts_oldest_without_refresh_on_duplicate() {
        let mut dedup = SubmissionDeduplicator::default();
        let now = Instant::now();
        for index in 0..MAX_TRACKED_REQUEST_IDS {
            dedup.record_accepted("thread", &format!("req-{index}"), now);
        }
        assert!(dedup.contains("thread", "req-0", now));
        dedup.record_accepted("thread", "new-req", now);
        assert_eq!(dedup.accepted.len(), MAX_TRACKED_REQUEST_IDS);
        assert!(!dedup.contains("thread", "req-0", now));
        assert!(dedup.contains("thread", "req-1", now));
        assert!(dedup.contains("thread", "new-req", now));
    }

    #[test]
    fn main_console_is_created_on_open_and_listed_first() {
        let root = temp_root("fw-threads-main-console");
        let store = ThreadStore::open(&root).unwrap();
        let listed = store.list_threads().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, MAIN_CONSOLE_THREAD_ID);
        assert_eq!(listed[0].title, MAIN_CONSOLE_THREAD_TITLE);
        assert_eq!(listed[0].role.as_deref(), Some(MAIN_CONSOLE_ROLE));
        assert!(is_main_console(&listed[0]));
        // Real harness defaults, never sentinel display strings.
        assert_eq!(listed[0].provider, crate::harness_api::DEFAULT_HARNESS_TARGET);
        assert_eq!(listed[0].model, crate::native_harness::DEFAULT_BONSAI_MODEL);
        assert!(validate_model(&listed[0].model).is_ok());

        // A newer thread must still sort after the Main Console.
        let later = Utc::now() + chrono::Duration::hours(1);
        store
            .create_thread(
                NewThread {
                    id: Some("thr_newer".into()),
                    title: "Newer".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                later,
            )
            .unwrap();
        let listed = store.list_threads().unwrap();
        assert_eq!(listed[0].id, MAIN_CONSOLE_THREAD_ID);
        assert_eq!(listed[1].id, "thr_newer");
    }

    #[test]
    fn main_console_is_recreated_and_cannot_be_duplicated() {
        let root = temp_root("fw-threads-main-console-heal");
        let store = ThreadStore::open(&root).unwrap();
        let first = store.ensure_main_console().unwrap();
        let again = ThreadStore::open(&root).unwrap().ensure_main_console().unwrap();
        assert_eq!(first.created_at, again.created_at);
        let err = store
            .create_thread(
                NewThread {
                    id: Some(MAIN_CONSOLE_THREAD_ID.into()),
                    title: "Imposter".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                Utc::now(),
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::AlreadyExists(_)));
        // Self-heal when the file is removed behind the store's back.
        std::fs::remove_file(root.join("sessions/threads/main-console.json")).unwrap();
        let listed = store.list_threads().unwrap();
        assert_eq!(listed[0].id, MAIN_CONSOLE_THREAD_ID);
    }

    #[test]
    fn main_console_is_protected_from_removal() {
        assert!(ThreadStore::ensure_removable(MAIN_CONSOLE_THREAD_ID).is_err());
        assert!(ThreadStore::ensure_removable("thr_other").is_ok());
    }

    #[test]
    fn sanitize_handoff_redacts_inline_secret_values() {
        for (input, expected) in [
            (
                "user: bob, password: hunter2",
                "user: bob, password: <redacted>",
            ),
            (
                r#"{"user":"bob","token":"abc123def"}"#,
                r#"{"user":"bob","token":"<redacted>"}"#,
            ),
            (
                r#"curl -H "X-Foo: 1" -H "Authorization: Bearer abc""#,
                r#"curl -H "X-Foo: 1" -H "Authorization: <redacted>""#,
            ),
            (
                "At 10:30 the password: hunter2 worked",
                "At 10:30 the password: <redacted>",
            ),
            (
                r#"password: first, 'token': 'second', user: bob"#,
                r#"password: <redacted>, 'token': '<redacted>', user: bob"#,
            ),
            (
                r#"{"headers":{"X-Custom":"secret-value"},"user":"bob","token":"escaped\"value"}"#,
                r#"{"headers":<redacted>,"user":"bob","token":"<redacted>"}"#,
            ),
        ] {
            assert_eq!(sanitize_handoff(input).unwrap(), expected);
        }
    }

    #[test]
    fn sanitize_handoff_redacts_markdown_auth_schemes_passphrases_multiline_and_compound_keys() {
        // 1. Markdown bold/italic/code markup after `:` must not block redacting the real value.
        let md = sanitize_handoff("- **Password:** hunter2, user: bob").unwrap();
        assert_eq!(md, "- **Password:** <redacted>, user: bob");
        assert!(!md.contains("hunter2"));

        let md_italic = sanitize_handoff("- _Password:_ hunter2, user: bob").unwrap();
        assert_eq!(md_italic, "- _Password:_ <redacted>, user: bob");

        let md_code = sanitize_handoff("- `Password:` hunter2, user: bob").unwrap();
        assert_eq!(md_code, "- `Password:` <redacted>, user: bob");

        // 2. Every auth scheme (Token, Digest, Basic, Bearer, etc.) is redacted in full.
        let auth_token = sanitize_handoff("Use header Authorization: Token abc123opaque").unwrap();
        assert_eq!(auth_token, "Use header Authorization: <redacted>");
        assert!(!auth_token.contains("abc123opaque"));

        let auth_digest = sanitize_handoff(
            r#"Use header Authorization: Digest username="Mufasa", response="6629fae49393""#,
        )
        .unwrap();
        assert_eq!(auth_digest, "Use header Authorization: <redacted>");
        assert!(!auth_digest.contains("Mufasa"));
        assert!(!auth_digest.contains("6629fae49393"));

        // 3. Multi-word passphrases after a forbidden key are redacted up to delimiter or EOL.
        let phrase = sanitize_handoff("the password: correct horse battery staple").unwrap();
        assert_eq!(phrase, "the password: <redacted>");
        for leaked in ["correct", "horse", "battery", "staple"] {
            assert!(!phrase.contains(leaked));
        }

        // 4. Empty value on forbidden-key line redacts the next non-empty line.
        assert!(matches!(
            sanitize_handoff("password:\n  hunter2"),
            Err(StoreError::InvalidInput(_))
        ));
        let multiline = sanitize_handoff("Continue task.\npassword:\n  hunter2\nNext.").unwrap();
        assert_eq!(multiline, "Continue task.\n<redacted>\n<redacted>\nNext.");
        assert!(!multiline.contains("hunter2"));

        let multiline_blank =
            sanitize_handoff("Continue task.\n- **Password:**\n\n  hunter2\nNext.").unwrap();
        assert_eq!(
            multiline_blank,
            "Continue task.\n<redacted>\n\n<redacted>\nNext."
        );
        assert!(!multiline_blank.contains("hunter2"));

        // 5. Compound keys with `=` and short `pwd:` keys are redacted.
        assert!(matches!(
            sanitize_handoff("myPassword=hunter2"),
            Err(StoreError::InvalidInput(_))
        ));
        let compound_inline = sanitize_handoff("Use myPassword=hunter2, user: bob").unwrap();
        assert_eq!(compound_inline, "Use myPassword=<redacted>, user: bob");
        assert!(!compound_inline.contains("hunter2"));

        assert!(matches!(
            sanitize_handoff("pwd: hunter2"),
            Err(StoreError::InvalidInput(_))
        ));
        let pwd_inline = sanitize_handoff("user: bob, pwd: hunter2").unwrap();
        assert_eq!(pwd_inline, "user: bob, pwd: <redacted>");
        assert!(!pwd_inline.contains("hunter2"));
    }

    #[test]
    fn sanitize_handoff_blocks_escaped_quote_multi_tick_doubled_quote_and_fence_bypasses() {
        // 1. Escaped quotes inside quoted headers must not terminate redaction early.
        let digest_escaped = sanitize_handoff(
            r#"curl -H "Authorization: Digest username=\"Mufasa\", response=\"6629fae49393\"""#,
        )
        .unwrap();
        assert_eq!(digest_escaped, r#"curl -H "Authorization: <redacted>""#);
        assert!(!digest_escaped.contains("Mufasa"));
        assert!(!digest_escaped.contains("6629fae49393"));

        let secret_escaped = sanitize_handoff(r#"curl -H "X-Secret: foo\"bar""#).unwrap();
        assert_eq!(secret_escaped, r#"curl -H "X-Secret: <redacted>""#);
        assert!(!secret_escaped.contains("foo"));
        assert!(!secret_escaped.contains("bar"));

        let single_escaped = sanitize_handoff(r#"curl -H 'X-Secret: foo\'bar'"#).unwrap();
        assert_eq!(single_escaped, r#"curl -H 'X-Secret: <redacted>'"#);
        assert!(!single_escaped.contains("foo"));
        assert!(!single_escaped.contains("bar"));

        // 2. Multi-backtick spans and doubled quotes must not bypass redaction.
        let double_ticks = sanitize_handoff("user: bob, password: ``hunter2``, role: dev").unwrap();
        assert_eq!(
            double_ticks,
            "user: bob, password: ``<redacted>``, role: dev"
        );
        assert!(!double_ticks.contains("hunter2"));

        let nested_ticks =
            sanitize_handoff("user: bob, password: ``my`secret``, role: dev").unwrap();
        assert_eq!(
            nested_ticks,
            "user: bob, password: ``<redacted>``, role: dev"
        );
        assert!(!nested_ticks.contains("secret"));

        let unclosed_ticks = sanitize_handoff("user: bob, password: ``hunter2").unwrap();
        assert_eq!(unclosed_ticks, "user: bob, password: <redacted>");
        assert!(!unclosed_ticks.contains("hunter2"));

        let doubled_quotes =
            sanitize_handoff(r#"user: bob, password: ""hunter2"", role: dev"#).unwrap();
        assert_eq!(
            doubled_quotes,
            r#"user: bob, password: ""<redacted>"", role: dev"#
        );
        assert!(!doubled_quotes.contains("hunter2"));

        let doubled_unclosed = sanitize_handoff(r#"user: bob, password: ""hunter2"#).unwrap();
        assert_eq!(doubled_unclosed, "user: bob, password: <redacted>");
        assert!(!doubled_unclosed.contains("hunter2"));

        let doubled_single =
            sanitize_handoff("user: bob, password: ''hunter2'', role: dev").unwrap();
        assert_eq!(
            doubled_single,
            "user: bob, password: ''<redacted>'', role: dev"
        );
        assert!(!doubled_single.contains("hunter2"));

        // Legitimate empty quoted value in JSON still preserves surrounding fields.
        let empty_json = sanitize_handoff(r#"{"password":"","user":"bob"}"#).unwrap();
        assert_eq!(empty_json, r#"{"password":"<redacted>","user":"bob"}"#);

        // 3. Empty-value next-line edge cases: lone closing enclosing_quote, markdown fence, chained headers.
        let lone_quote_next =
            sanitize_handoff("Continue task.\n\"Password:\"\nhunter2\nNext.").unwrap();
        assert_eq!(
            lone_quote_next,
            "Continue task.\n<redacted>\n<redacted>\nNext."
        );
        assert!(!lone_quote_next.contains("hunter2"));

        let fenced_secret =
            sanitize_handoff("Continue task.\nPassword:\n```\nhunter2\n```\nNext.").unwrap();
        assert_eq!(
            fenced_secret,
            "Continue task.\n<redacted>\n<redacted>\n<redacted>\n```\nNext."
        );
        assert!(!fenced_secret.contains("hunter2"));

        let fenced_lang =
            sanitize_handoff("Continue task.\nPassword:\n```text\nhunter2\n```\nNext.").unwrap();
        assert!(!fenced_lang.contains("hunter2"));
        assert!(fenced_lang.contains("Next."));

        let chained_headers =
            sanitize_handoff("Continue task.\nCredentials:\nPassword:\nhunter2\nNext.").unwrap();
        assert_eq!(
            chained_headers,
            "Continue task.\n<redacted>\n<redacted>\n<redacted>\nNext."
        );
        assert!(!chained_headers.contains("hunter2"));
    }

    #[test]
    fn clear_events_are_capped_and_stored_in_rollback_compatible_sidecar() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyStoredThread {
            schema_version: u8,
            thread: LegacyThreadRecord,
            #[serde(default)]
            message_count: Option<usize>,
        }
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyThreadRecord {
            id: String,
            #[allow(dead_code)]
            title: String,
            #[allow(dead_code)]
            provider: String,
            #[allow(dead_code)]
            model: String,
            #[allow(dead_code)]
            created_at: String,
            #[allow(dead_code)]
            updated_at: String,
            messages: Vec<ThreadMessage>,
        }

        let root = temp_root("fw-threads-clear-cap");
        let store = ThreadStore::open(&root).unwrap();
        let base = fixed_time("2026-12-06T10:00:00Z");
        store
            .create_thread(
                NewThread {
                    id: Some("thr_cap".into()),
                    title: "Capped Clears".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                base,
            )
            .unwrap();
        let (first_msg, _) = store
            .append_message(
                "thr_cap",
                NewMessage {
                    id: Some("msg_init".into()),
                    role: "user".into(),
                    content: "initial".into(),
                    finish_reason: None,
                    partial: false,
                },
                base,
            )
            .unwrap();

        let mut last_id = first_msg.id;
        let total_clears = MAX_CLEAR_EVENTS + 6;
        let mut expected_handoff_ids = Vec::new();
        for idx in 1..=total_clears {
            let ts = base + chrono::Duration::seconds(idx as i64);
            let cleared = store
                .clear_with_handoff("thr_cap", &last_id, &format!("Handoff #{idx}"), ts)
                .unwrap();
            last_id = cleared.messages[0].id.clone();
            expected_handoff_ids.push(last_id.clone());
        }

        // Only the last MAX_CLEAR_EVENTS (64) entries are retained, in chronological order.
        let reopened = ThreadStore::open(&root).unwrap();
        let loaded = reopened.get_thread("thr_cap").unwrap();
        assert_eq!(loaded.clear_events.len(), MAX_CLEAR_EVENTS);
        let retained_ids: Vec<&str> = loaded
            .clear_events
            .iter()
            .map(|e| e.handoff_message_id.as_str())
            .collect();
        let expected_tail: Vec<&str> = expected_handoff_ids[6..]
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(retained_ids, expected_tail);

        // Older `deny_unknown_fields` ThreadRecord parser can still read the thread file on rollback.
        let raw_thread = fs::read(reopened.threads_dir().join("thr_cap.json")).unwrap();
        let legacy: LegacyStoredThread = parse_strict_record(&raw_thread, MAX_THREAD_FILE_BYTES)
            .expect("thread file must stay compatible with older deny_unknown_fields parsers");
        assert_eq!(legacy.schema_version, STORE_SCHEMA_VERSION);
        assert_eq!(legacy.thread.id, "thr_cap");
        assert!(legacy.thread.messages.is_empty());
        assert_eq!(legacy.message_count, Some(1));

        // Sidecar audit file exists separately and fails closed if corrupted.
        let sidecar_path = reopened.clear_events_dir().join("thr_cap.json");
        assert!(sidecar_path.is_file());
        fs::write(&sidecar_path, b"{not valid json").unwrap();
        assert!(matches!(
            reopened.get_thread("thr_cap"),
            Err(StoreError::Corrupt(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    /// Strict model of the base (pre-clear) on-disk thread format: unknown fields fail.
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BaseThreadRecord {
        id: String,
        title: String,
        provider: String,
        model: String,
        created_at: String,
        updated_at: String,
        messages: Vec<ThreadMessage>,
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BaseStoredThread {
        schema_version: u8,
        thread: BaseThreadRecord,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_count: Option<usize>,
    }

    // Read a thread the way the base reader does: strict metadata plus `<id>.messages.jsonl`.
    fn base_read(threads_dir: &Path, id: &str) -> (BaseStoredThread, Vec<ThreadMessage>) {
        let raw = fs::read(threads_dir.join(format!("{id}.json"))).unwrap();
        let stored: BaseStoredThread = parse_strict_record(&raw, MAX_THREAD_FILE_BYTES)
            .expect("metadata must parse with the strict base-format reader");
        assert_eq!(stored.schema_version, STORE_SCHEMA_VERSION);
        assert!(stored.thread.messages.is_empty());
        let log = fs::read_to_string(threads_dir.join(format!("{id}.messages.jsonl"))).unwrap();
        let messages: Vec<ThreadMessage> = log
            .lines()
            .map(|line| parse_strict_record(line.as_bytes(), MAX_THREAD_FILE_BYTES).unwrap())
            .collect();
        assert!(messages.len() >= stored.message_count.expect("log-backed thread"));
        (stored, messages)
    }

    // Append the way the base writer does: log line first, then metadata count.
    fn base_append(threads_dir: &Path, id: &str, message: &ThreadMessage) {
        let (mut stored, messages) = base_read(threads_dir, id);
        let mut log = OpenOptions::new()
            .append(true)
            .open(threads_dir.join(format!("{id}.messages.jsonl")))
            .unwrap();
        serde_json::to_writer(&mut log, message).unwrap();
        log.write_all(b"\n").unwrap();
        log.sync_all().unwrap();
        stored.message_count = Some(messages.len() + 1);
        stored.thread.updated_at.clone_from(&message.created_at);
        fs::write(
            threads_dir.join(format!("{id}.json")),
            serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
    }

    fn message_ids(thread: &ThreadRecord) -> Vec<&str> {
        thread.messages.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn clear_with_handoff_publishes_audit_only_after_log_commit() {
        let root = temp_root("fw-threads-audit-staged");
        let store = ThreadStore::open(&root).unwrap();
        let base = fixed_time("2026-12-06T10:00:00Z");
        new_thread(&store, "thr_order");
        store
            .append_message("thr_order", input("msg_1", "original history".into()), base)
            .unwrap();

        let audit = store.clear_events_dir().join("thr_order.json");
        let pending = store.clear_events_dir().join("thr_order.json.pending");
        let backup = store
            .threads_dir()
            .join("thr_order.messages.jsonl.pre-clear");
        let log = store.messages_path("thr_order");
        let metadata = store.thread_path("thr_order").unwrap();
        let steps = [pending.clone(), metadata.clone(), log.clone()];

        // Fail each pre-commit step, before and after its rename lands. A failed clear
        // must never surface as a completed clear in the audit history.
        for (fail_at, lands) in [(0, false), (0, true), (1, false), (1, true), (2, false)] {
            let mut seen = Vec::new();
            let err = store.clear_with_handoff_with_writer(
                "thr_order",
                "msg_1",
                "Handoff summary",
                base + chrono::Duration::seconds(1),
                |path, bytes| {
                    let step = seen.len();
                    seen.push(path.to_path_buf());
                    if step != fail_at {
                        return atomic(path, bytes, None);
                    }
                    if lands {
                        atomic(path, bytes, None)?;
                    }
                    Err(io::Error::other("injected write failure"))
                },
            );
            assert!(
                matches!(err, Err(StoreError::Io(_))),
                "step {fail_at} lands={lands}"
            );
            assert_eq!(seen, steps[..=fail_at], "step {fail_at} lands={lands}");
            assert!(!audit.exists(), "phantom audit at step {fail_at}");
            if fail_at == 2 {
                // A commit-step failure is ambiguous: staged state waits for reconciliation.
                assert!(pending.is_file() && backup.is_file());
            }
            let loaded = store.get_thread("thr_order").unwrap();
            assert_eq!(
                message_ids(&loaded),
                ["msg_1"],
                "step {fail_at} lands={lands}"
            );
            assert!(
                loaded.clear_events.is_empty(),
                "phantom event at step {fail_at}"
            );
            assert!(!audit.exists() && !pending.exists() && !backup.exists());
            let (stored, _) = base_read(store.threads_dir(), "thr_order");
            assert_eq!(stored.message_count, Some(1));
        }

        // A retry commits and publishes exactly one audit entry for the handoff.
        let mut seen = Vec::new();
        let cleared = store
            .clear_with_handoff_with_writer(
                "thr_order",
                "msg_1",
                "Final handoff",
                base + chrono::Duration::seconds(3),
                |path, bytes| {
                    seen.push(path.to_path_buf());
                    atomic(path, bytes, None)
                },
            )
            .unwrap();
        assert_eq!(seen, vec![pending.clone(), metadata, log, audit.clone()]);
        assert!(audit.is_file() && !pending.exists() && !backup.exists());
        assert_eq!(cleared.messages.len(), 1);
        assert_eq!(cleared.messages[0].content, "Final handoff");
        let loaded = ThreadStore::open(&root)
            .unwrap()
            .get_thread("thr_order")
            .unwrap();
        assert_eq!(loaded, cleared);
        assert_eq!(loaded.clear_events.len(), 1);
        assert_eq!(
            loaded.clear_events[0].handoff_message_id,
            cleared.messages[0].id
        );
        assert_eq!(loaded.clear_events[0].cleared_count, 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ambiguous_clear_commit_retains_both_logs_and_reconciles_under_lock() {
        let root = temp_root("fw-threads-clear-ambiguous");
        let store = ThreadStore::open(&root).unwrap();
        let base = fixed_time("2026-12-06T10:00:00Z");
        new_thread(&store, "thr_multi");
        for (idx, msg_id) in ["msg_1", "msg_2", "msg_3"].into_iter().enumerate() {
            store
                .append_message(
                    "thr_multi",
                    input(msg_id, format!("message {}", idx + 1)),
                    base + chrono::Duration::seconds(idx as i64 + 1),
                )
                .unwrap();
        }
        let log = store.messages_path("thr_multi");
        let metadata = store.thread_path("thr_multi").unwrap();
        let backup = store
            .threads_dir()
            .join("thr_multi.messages.jsonl.pre-clear");
        let pending = store.clear_events_dir().join("thr_multi.json.pending");
        let audit = store.clear_events_dir().join("thr_multi.json");
        let original_log_bytes = fs::read(&log).unwrap();

        // The metadata rename lands, then its directory sync fails. The log is untouched,
        // so the thread keeps its full history and records no clear.
        let err = store.clear_with_handoff_with_writer(
            "thr_multi",
            "msg_3",
            "Handoff summary",
            base + chrono::Duration::seconds(10),
            |path, bytes| {
                atomic(path, bytes, None)?;
                if path == metadata {
                    return Err(io::Error::other("directory sync failed after rename"));
                }
                Ok(())
            },
        );
        assert!(matches!(err, Err(StoreError::Io(_))));
        assert_eq!(fs::read(&log).unwrap(), original_log_bytes);
        assert!(!backup.exists() && !pending.exists() && !audit.exists());
        let loaded = store.get_thread("thr_multi").unwrap();
        assert_eq!(message_ids(&loaded), ["msg_1", "msg_2", "msg_3"]);
        assert!(loaded.clear_events.is_empty());

        // The log rename (the commit) lands, then its directory sync fails. Nothing is
        // deleted: both logs and the staged audit survive for reconciliation.
        let err = store.clear_with_handoff_with_writer(
            "thr_multi",
            "msg_3",
            "Handoff summary",
            base + chrono::Duration::seconds(11),
            |path, bytes| {
                atomic(path, bytes, None)?;
                if path == log {
                    return Err(io::Error::other("directory sync failed after rename"));
                }
                Ok(())
            },
        );
        assert!(matches!(err, Err(StoreError::Io(_))));
        assert_eq!(fs::read(&backup).unwrap(), original_log_bytes);
        assert!(pending.is_file());
        assert!(!audit.exists());
        let (_, base_messages) = base_read(store.threads_dir(), "thr_multi");
        assert_eq!(base_messages.len(), 1);
        let handoff = base_messages[0].clone();
        assert_eq!(handoff.content, "Handoff summary");

        // The next locked access sees the committed handoff and publishes its audit.
        let reopened = ThreadStore::open(&root).unwrap();
        let loaded = reopened.get_thread("thr_multi").unwrap();
        assert_eq!(loaded.messages, vec![handoff.clone()]);
        assert_eq!(loaded.clear_events.len(), 1);
        assert_eq!(loaded.clear_events[0].handoff_message_id, handoff.id);
        assert_eq!(loaded.clear_events[0].cleared_count, 3);
        assert!(audit.is_file() && !pending.exists() && !backup.exists());

        let (_, appended) = reopened
            .append_message(
                "thr_multi",
                input("msg_4", "after clear".into()),
                base + chrono::Duration::seconds(12),
            )
            .unwrap();
        assert_eq!(message_ids(&appended), [handoff.id.as_str(), "msg_4"]);
        assert_eq!(appended.clear_events.len(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleared_thread_stays_readable_and_appendable_by_base_format_reader() {
        let root = temp_root("fw-threads-clear-base-format");
        let store = ThreadStore::open(&root).unwrap();
        let base = fixed_time("2026-12-06T10:00:00Z");
        new_thread(&store, "thr_base");
        store
            .append_message("thr_base", input("msg_1", "first".into()), base)
            .unwrap();
        store
            .append_message(
                "thr_base",
                input("msg_2", "second".into()),
                base + chrono::Duration::seconds(1),
            )
            .unwrap();

        let cleared = store
            .clear_with_handoff(
                "thr_base",
                "msg_2",
                "First handoff",
                base + chrono::Duration::seconds(2),
            )
            .unwrap();
        let handoff = cleared.messages[0].clone();

        // Only base-format files remain in the threads directory.
        let mut names: Vec<String> = fs::read_dir(store.threads_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != ".threads.lock")
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "main-console.json",
                "main-console.messages.jsonl",
                "thr_base.json",
                "thr_base.messages.jsonl"
            ]
        );

        // A rolled-back base reader reads the cleared thread from the original log path.
        let (stored, messages) = base_read(store.threads_dir(), "thr_base");
        assert_eq!(stored.message_count, Some(1));
        assert_eq!(messages, vec![handoff.clone()]);

        // A rolled-back base writer appends; the current store reads it back.
        let base_msg = ThreadMessage {
            id: "msg_base".into(),
            role: "user".into(),
            content: "written by base".into(),
            created_at: (base + chrono::Duration::seconds(3)).to_rfc3339(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: None,
        };
        base_append(store.threads_dir(), "thr_base", &base_msg);
        let reopened = ThreadStore::open(&root).unwrap();
        let loaded = reopened.get_thread("thr_base").unwrap();
        assert_eq!(loaded.messages, vec![handoff.clone(), base_msg.clone()]);
        assert_eq!(loaded.clear_events.len(), 1);

        // The current store appends and clears again; the base reader still follows.
        let (appended, _) = reopened
            .append_message(
                "thr_base",
                input("msg_3", "follow-up".into()),
                base + chrono::Duration::seconds(4),
            )
            .unwrap();
        let (_, messages) = base_read(reopened.threads_dir(), "thr_base");
        assert_eq!(messages, vec![handoff, base_msg, appended]);
        let cleared2 = reopened
            .clear_with_handoff(
                "thr_base",
                "msg_3",
                "Second handoff",
                base + chrono::Duration::seconds(5),
            )
            .unwrap();
        let (stored, messages) = base_read(reopened.threads_dir(), "thr_base");
        assert_eq!(stored.message_count, Some(1));
        assert_eq!(messages, cleared2.messages);
        assert_eq!(
            reopened.get_thread("thr_base").unwrap().clear_events.len(),
            2
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_with_handoff_migrates_legacy_inline_thread_first() {
        let root = temp_root("fw-threads-clear-legacy");
        let store = ThreadStore::open(&root).unwrap();
        let mut legacy = new_thread(&store, "thr_legacy");
        legacy.messages.push(ThreadMessage {
            id: "legacy_1".into(),
            role: "user".into(),
            content: "inline body".into(),
            created_at: legacy.created_at.clone(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: None,
        });
        atomic(
            &store.thread_path("thr_legacy").unwrap(),
            &serde_json::to_vec(&StoredThread {
                schema_version: STORE_SCHEMA_VERSION,
                thread: StoredThreadBody::from(&legacy),
                message_count: None,
            })
            .unwrap(),
            None,
        )
        .unwrap();
        fs::remove_file(store.messages_path("thr_legacy")).unwrap();

        let cleared = store
            .clear_with_handoff(
                "thr_legacy",
                "legacy_1",
                "Legacy handoff",
                fixed_time("2026-12-06T10:00:00Z"),
            )
            .unwrap();
        let (stored, messages) = base_read(store.threads_dir(), "thr_legacy");
        assert_eq!(stored.message_count, Some(1));
        assert_eq!(messages, cleared.messages);
        assert_eq!(store.get_thread("thr_legacy").unwrap(), cleared);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clear_with_handoff_holds_lock_across_read_validate_and_persist() {
        let root = temp_root("fw-threads-clear-lock");
        let store = ThreadStore::open(&root).unwrap();
        let base = fixed_time("2026-12-06T10:00:00Z");
        new_thread(&store, "thr_lock");
        let (_, mut thread) = store
            .append_message("thr_lock", input("msg_1", "first".into()), base)
            .unwrap();

        // Hold the thread lock while spawning a concurrent clear that expects `msg_1`.
        let lock = store.thread_lock().unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let worker_store = store.clone();
        let handle = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            worker_store.clear_with_handoff(
                "thr_lock",
                "msg_1",
                "Stale handoff",
                base + chrono::Duration::seconds(5),
            )
        });
        started_rx.recv().unwrap();
        // Give the worker a moment to enter `clear_with_handoff` and block on `thread_lock()`.
        std::thread::sleep(std::time::Duration::from_millis(50));

        // Simulate an in-flight append committing `msg_2` before releasing the lock.
        let msg_2 = ThreadMessage {
            id: "msg_2".into(),
            role: "user".into(),
            content: "concurrent append".into(),
            created_at: (base + chrono::Duration::seconds(2)).to_rfc3339(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: None,
        };
        let mut log = OpenOptions::new()
            .append(true)
            .open(store.messages_path("thr_lock"))
            .unwrap();
        serde_json::to_writer(&mut log, &msg_2).unwrap();
        log.write_all(b"\n").unwrap();
        log.sync_all().unwrap();
        drop(log);
        thread.messages.push(msg_2);
        thread.updated_at = (base + chrono::Duration::seconds(2)).to_rfc3339();
        store.write_thread_metadata(&thread).unwrap();
        drop(lock);

        let result = handle.join().unwrap();
        assert!(matches!(result, Err(StoreError::HistoryChanged)));
        let final_thread = store.get_thread("thr_lock").unwrap();
        let ids: Vec<&str> = final_thread
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, vec!["msg_1", "msg_2"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn context_policy_uses_versioned_envelope_and_fails_closed() {
        let root = temp_root("fw-context-policy-envelope");
        let store = ThreadStore::open(&root).unwrap();
        let policy = ContextPolicy {
            auto_compact_enabled: true,
            auto_compact_threshold_pct: 90,
            auto_clear_enabled: true,
            auto_clear_trigger: crate::context_policy::AutoClearTrigger::At95PctFull,
            context_window_k_tokens: Some(128),
            ..ContextPolicy::default()
        };
        store.set_context_policy(policy.clone()).unwrap();

        let policy_path = root.join(SESSIONS_DIR).join("context-policy.json");
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&policy_path).unwrap()).unwrap();
        assert_eq!(raw["schema_version"], STORE_SCHEMA_VERSION);
        assert_eq!(
            raw["context_policy"]["auto_compact_threshold_pct"],
            serde_json::json!(90)
        );
        assert_eq!(store.context_policy().unwrap(), policy);

        // Unknown schema_version must fail closed.
        for bad_version in [0u8, STORE_SCHEMA_VERSION + 1] {
            let bad = serde_json::json!({
                "schema_version": bad_version,
                "context_policy": policy,
            });
            fs::write(&policy_path, bad.to_string()).unwrap();
            assert!(matches!(
                store.context_policy(),
                Err(StoreError::Corrupt(_))
            ));
        }

        // Unwrapped flat ContextPolicy without envelope must fail closed.
        fs::write(&policy_path, serde_json::to_vec(&policy).unwrap()).unwrap();
        assert!(matches!(
            store.context_policy(),
            Err(StoreError::Corrupt(_))
        ));

        // Unknown top-level field in envelope must fail closed.
        let extra = serde_json::json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "context_policy": policy,
            "unexpected": true,
        });
        fs::write(&policy_path, extra.to_string()).unwrap();
        assert!(matches!(
            store.context_policy(),
            Err(StoreError::Corrupt(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_thread_cleans_up_orphan_clear_events_sidecar() {
        let root = temp_root("fw-threads-orphan-sidecar");
        let store = ThreadStore::open(&root).unwrap();
        let base = fixed_time("2026-12-06T10:00:00Z");

        let orphan_path = store.clear_events_dir().join("thr_orphan.json");
        let stale = StoredClearEvents {
            schema_version: STORE_SCHEMA_VERSION,
            thread_id: "thr_orphan".into(),
            clear_events: vec![ThreadClearEvent {
                cleared_at: base.to_rfc3339(),
                cleared_count: 5,
                handoff_message_id: "msg_stale".into(),
            }],
        };
        fs::write(&orphan_path, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(orphan_path.is_file());
        let orphan_pending = store.clear_events_dir().join("thr_orphan.json.pending");
        fs::write(&orphan_pending, serde_json::to_vec(&stale).unwrap()).unwrap();
        let orphan_backup = store
            .threads_dir()
            .join("thr_orphan.messages.jsonl.pre-clear");
        fs::write(&orphan_backup, b"{\"stale\":true}\n").unwrap();

        let created = store
            .create_thread(
                NewThread {
                    id: Some("thr_orphan".into()),
                    title: "Fresh Thread".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                base,
            )
            .unwrap();
        assert!(created.clear_events.is_empty());
        assert!(!orphan_path.exists());
        assert!(!orphan_pending.exists() && !orphan_backup.exists());

        let loaded = store.get_thread("thr_orphan").unwrap();
        assert!(loaded.clear_events.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_handoff_redacts_standalone_passphrases() {
        assert_eq!(
            sanitize_handoff("Continue the task.\nPassword: multiword passphrase").unwrap(),
            "Continue the task.\n<redacted>"
        );
    }

    fn fixed_time(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn validate_id_accepts_safe_ids_and_rejects_traversal_and_reserved_names() {
        for ok in [
            "thr_0123456789abcdef",
            "A",
            "task-1_foo",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(validate_id(ok).is_ok(), "{ok}");
        }
        let too_long = "a".repeat(MAX_ID_LEN + 1);
        for bad in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            "a..b",
            "foo.json",
            "-leading-dash",
            "_leading_underscore",
            "space here",
            "colon:stream",
            "null\0byte",
            "CON",
            "nul",
            "Com1",
            "LPT9",
            &too_long,
        ] {
            assert!(
                matches!(validate_id(bad), Err(StoreError::InvalidInput(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn thread_and_message_lifecycle_persists_across_reopen() {
        let root = temp_root("fw-threads-lifecycle");
        let store = ThreadStore::open(&root).unwrap();
        let t1 = fixed_time("2026-12-06T10:00:00Z");
        let t2 = fixed_time("2026-12-06T10:05:00Z");
        let t3 = fixed_time("2026-12-06T10:10:00Z");

        let first = store
            .create_thread(
                NewThread {
                    id: Some("thread-alpha".into()),
                    title: "  Phase 1A  ".into(),
                    provider: "Claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                t1,
            )
            .unwrap();
        assert_eq!(first.id, "thread-alpha");
        assert_eq!(first.title, "Phase 1A");
        assert_eq!(first.provider, "claude");
        assert!(first.messages.is_empty());

        let second = store
            .create_thread(
                NewThread {
                    id: None,
                    title: "Second thread".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    project_id: None,
                },
                t2,
            )
            .unwrap();
        assert!(second.id.starts_with("thr_"));

        // Duplicate explicit ID fails cleanly.
        assert!(matches!(
            store.create_thread(
                NewThread {
                    id: Some("thread-alpha".into()),
                    title: "Dup".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                t2
            ),
            Err(StoreError::AlreadyExists(_))
        ));

        let (msg, updated) = store
            .append_message(
                "thread-alpha",
                NewMessage {
                    id: Some("msg-1".into()),
                    role: "user".into(),
                    content: "Start cutover".into(),
                    finish_reason: None,
                    partial: false,
                },
                t3,
            )
            .unwrap();
        assert_eq!(msg.id, "msg-1");
        assert_eq!(updated.messages.len(), 1);
        assert_eq!(updated.updated_at, t3.to_rfc3339());

        // Reopen from disk and confirm ordering (newest updated first) + schema envelope.
        let reopened = ThreadStore::open(&root).unwrap();
        let list = reopened.list_threads().unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, MAIN_CONSOLE_THREAD_ID);
        assert_eq!(list[1].id, "thread-alpha");
        assert_eq!(list[2].id, second.id);
        assert_eq!(reopened.get_thread("thread-alpha").unwrap(), updated);

        let raw: serde_json::Value = serde_json::from_slice(
            &fs::read(reopened.threads_dir().join("thread-alpha.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(raw["schema_version"], STORE_SCHEMA_VERSION);

        let _ = fs::remove_dir_all(&root);
    }

    fn new_thread(store: &ThreadStore, id: &str) -> ThreadRecord {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: "Test thread".into(),
                    provider: "codex".into(),
                    model: "m".into(),
                    project_id: None,
                },
                fixed_time("2026-12-06T10:00:00Z"),
            )
            .unwrap()
    }

    fn input(id: &str, content: String) -> NewMessage {
        NewMessage {
            id: Some(id.into()),
            role: "user".into(),
            content,
            finish_reason: None,
            partial: false,
        }
    }

    #[test]
    fn hundred_appends_write_under_ten_percent_of_full_rewrites() {
        let root = temp_root("fw-threads-write-volume");
        let store = ThreadStore::open(&root).unwrap();
        let mut thread = new_thread(&store, "volume");
        let log = store.messages_path(&thread.id);
        let metadata = store.thread_path(&thread.id).unwrap();
        let mut previous_log_size = 0;
        let mut written = 0;
        let mut rewrite_bytes = 0;
        for i in 0..100 {
            let (_, updated) = store
                .append_message(
                    "volume",
                    input(&format!("msg-{i}"), "x".repeat(32 * 1024)),
                    fixed_time("2026-12-06T10:05:00Z"),
                )
                .unwrap();
            thread = updated;
            let log_size = fs::metadata(&log).unwrap().len();
            // Each atomic replacement writes this metadata payload once.
            written += log_size - previous_log_size + fs::metadata(&metadata).unwrap().len();
            previous_log_size = log_size;
            rewrite_bytes += serde_json::to_vec(&serde_json::json!({
                "schema_version": STORE_SCHEMA_VERSION,
                "thread": thread,
            }))
            .unwrap()
            .len() as u64;
        }
        println!("append bytes: {written}; full rewrite bytes: {rewrite_bytes}");
        assert!(written * 10 <= rewrite_bytes);
        drop(store);
        let reopened = ThreadStore::open(&root).unwrap();
        assert_eq!(thread.messages.len(), 100);
        assert_eq!(reopened.get_thread("volume").unwrap(), thread);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn maximum_size_messages_round_trip_beyond_legacy_limit() {
        let root = temp_root("fw-threads-large");
        let store = ThreadStore::open(&root).unwrap();
        let mut thread = new_thread(&store, "large");
        for i in 0..33 {
            // NUL exercises the maximum JSON escape expansion as well.
            let content = if i == 0 { '\0' } else { 'x' }.to_string();
            (_, thread) = store
                .append_message(
                    "large",
                    input(
                        &format!("msg-{i}"),
                        content.repeat(MAX_MESSAGE_CONTENT_BYTES),
                    ),
                    fixed_time("2026-12-06T10:05:00Z"),
                )
                .unwrap();
        }
        assert_eq!(thread.messages.len(), 33);
        assert!(
            fs::metadata(store.messages_path("large")).unwrap().len()
                > MAX_THREAD_FILE_BYTES as u64
        );
        drop(store);
        assert_eq!(
            ThreadStore::open(&root)
                .unwrap()
                .get_thread("large")
                .unwrap(),
            thread
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_migration_and_restart_recover_complete_lines_and_discard_partial_tail() {
        let root = temp_root("fw-threads-recovery");
        let store = ThreadStore::open(&root).unwrap();
        let mut legacy = new_thread(&store, "recovery");
        let first = ThreadMessage {
            id: "first".into(),
            role: "user".into(),
            content: "legacy body".into(),
            created_at: legacy.created_at.clone(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: None,
        };
        legacy.messages.push(first.clone());
        let path = store.thread_path("recovery").unwrap();
        atomic(
            &path,
            &serde_json::to_vec(&StoredThread {
                schema_version: STORE_SCHEMA_VERSION,
                thread: StoredThreadBody::from(&legacy),
                message_count: None,
            })
            .unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(store.get_thread("recovery").unwrap(), legacy);
        let now = fixed_time("2026-12-06T10:05:00Z");
        let (second, _) = store
            .append_message("recovery", input("second", "new body".into()), now)
            .unwrap();
        let third = ThreadMessage {
            id: "third".into(),
            role: "assistant".into(),
            content: "synced before metadata".into(),
            created_at: fixed_time("2026-12-06T10:10:00Z").to_rfc3339(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: None,
        };
        let mut log = OpenOptions::new()
            .append(true)
            .open(store.messages_path("recovery"))
            .unwrap();
        serde_json::to_writer(&mut log, &third).unwrap();
        log.write_all(b"\n{\"id\":\"partial").unwrap();
        log.sync_all().unwrap();
        drop(log);
        drop(store);

        let reopened = ThreadStore::open(&root).unwrap();
        let recovered = reopened.get_thread("recovery").unwrap();
        assert_eq!(recovered.updated_at, third.created_at);
        assert_eq!(recovered.messages, [first, second, third]);
        assert!(matches!(
            reopened.append_message("recovery", input("third", "duplicate".into()), now),
            Err(StoreError::AlreadyExists(_))
        ));
        let (fourth, updated) = reopened
            .append_message("recovery", input("fourth", "after repair".into()), now)
            .unwrap();
        assert_eq!(&updated.messages[..3], recovered.messages.as_slice());
        assert_eq!(updated.messages[3], fourth);
        new_thread(&reopened, "other");
        reopened
            .append_message("other", input("third", "allowed".into()), now)
            .unwrap();
        drop(reopened);
        assert_eq!(
            ThreadStore::open(&root)
                .unwrap()
                .get_thread("recovery")
                .unwrap(),
            updated
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn synced_message_survives_metadata_write_failure_without_duplicate() {
        let root = temp_root("fw-threads-metadata-failure");
        let mut store = ThreadStore::open(&root).unwrap();
        new_thread(&store, "committed");
        let now = fixed_time("2026-12-06T10:05:00Z");
        store.fail_metadata_write = true;
        let (_, updated) = store
            .append_message("committed", input("first", "durable".into()), now)
            .unwrap();
        let reopened = ThreadStore::open(&root).unwrap();
        let path = reopened.thread_path("committed").unwrap();
        assert_eq!(
            reopened
                .read_thread_file("committed", &path)
                .unwrap()
                .message_count,
            Some(0)
        );
        assert_eq!(reopened.get_thread("committed").unwrap(), updated);
        assert!(matches!(
            reopened.append_message("committed", input("first", "durable".into()), now),
            Err(StoreError::AlreadyExists(_))
        ));
        assert_eq!(reopened.get_thread("committed").unwrap().messages.len(), 1);
        reopened
            .append_message("committed", input("second", "next".into()), now)
            .unwrap();
        assert_eq!(
            reopened
                .read_thread_file("committed", &path)
                .unwrap()
                .message_count,
            Some(2)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn thread_log_cap_bounds_appends_and_reads() {
        let root = temp_root("fw-threads-log-cap");
        let mut store = ThreadStore::open(&root).unwrap();
        new_thread(&store, "bounded");
        let now = fixed_time("2026-12-06T10:05:00Z");
        let (_, updated) = store
            .append_message("bounded", input("first", "body".into()), now)
            .unwrap();
        let path = store.messages_path("bounded");
        let original = fs::read(&path).unwrap();
        store.max_thread_log_bytes = original.len() as u64;
        assert!(matches!(
            store.append_message("bounded", input("second", "body".into()), now),
            Err(StoreError::InvalidInput(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(store.get_thread("bounded").unwrap(), updated);
        store.max_thread_log_bytes -= 1;
        assert!(matches!(
            store.get_thread("bounded"),
            Err(StoreError::Corrupt(_))
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_an_uncommitted_final_invalid_line_is_recoverable() {
        let root = temp_root("fw-threads-invalid-tail");
        let store = ThreadStore::open(&root).unwrap();
        new_thread(&store, "recover");
        let now = fixed_time("2026-12-06T10:05:00Z");
        let (_, committed) = store
            .append_message("recover", input("first", "body".into()), now)
            .unwrap();
        let path = store.messages_path("recover");
        let original = fs::read(&path).unwrap();
        let mut invalid_role = committed.messages[0].clone();
        invalid_role.role = "invalid".into();
        let mut invalid_role_line = serde_json::to_vec(&invalid_role).unwrap();
        invalid_role_line.push(b'\n');
        for bad_line in [b"{invalid}\n".as_slice(), invalid_role_line.as_slice()] {
            fs::write(&path, bad_line).unwrap();
            assert!(matches!(
                store.get_thread("recover"),
                Err(StoreError::Corrupt(_))
            ));
            fs::write(&path, [&original[..], bad_line, b"partial"].concat()).unwrap();
            assert!(matches!(
                store.get_thread("recover"),
                Err(StoreError::Corrupt(_))
            ));
            fs::write(&path, [&original[..], bad_line].concat()).unwrap();
            assert_eq!(store.get_thread("recover").unwrap(), committed);
            let (_, repaired) = store
                .append_message("recover", input("second", "body".into()), now)
                .unwrap();
            assert_eq!(store.get_thread("recover").unwrap(), repaired);
            fs::write(&path, &original).unwrap();
            store.write_thread_metadata(&committed).unwrap();
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_new_format_log_is_corrupt() {
        let root = temp_root("fw-threads-missing-log");
        let store = ThreadStore::open(&root).unwrap();
        new_thread(&store, "missing");
        fs::remove_file(store.messages_path("missing")).unwrap();
        assert!(matches!(
            store.get_thread("missing"),
            Err(StoreError::Corrupt(message)) if message == "message log missing"
        ));
        assert!(matches!(
            store.append_message(
                "missing",
                input("first", "body".into()),
                fixed_time("2026-12-06T10:05:00Z"),
            ),
            Err(StoreError::Corrupt(message)) if message == "message log missing"
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delegate_lifecycle_and_state_transitions_are_enforced() {
        let root = temp_root("fw-delegates-lifecycle");
        let store = ThreadStore::open(&root).unwrap();
        let t1 = fixed_time("2026-12-06T10:00:00Z");
        let t2 = fixed_time("2026-12-06T10:01:00Z");
        let t3 = fixed_time("2026-12-06T10:02:00Z");

        // Creating a delegate for a missing parent thread fails closed.
        assert!(matches!(
            store.create_delegate(
                NewDelegate {
                    id: None,
                    parent_thread_id: "missing-parent".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    worktree: None,
                },
                t1
            ),
            Err(StoreError::NotFound(_))
        ));

        let parent = store
            .create_thread(
                NewThread {
                    id: Some("parent-1".into()),
                    title: "Parent".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                t1,
            )
            .unwrap();

        let run = store
            .create_delegate(
                NewDelegate {
                    id: Some("del-1".into()),
                    parent_thread_id: parent.id,
                    provider: "agy".into(),
                    model: "gemini-3-pro".into(),
                    worktree: Some("C:/wt/task-1".into()),
                },
                t1,
            )
            .unwrap();
        assert_eq!(run.state, DelegateState::Starting);
        assert_eq!(run.worktree.as_deref(), Some("C:/wt/task-1"));
        assert!(run.summary.is_none());

        let working = store
            .transition_delegate("del-1", DelegateState::Working, None, t2)
            .unwrap();
        assert_eq!(working.state, DelegateState::Working);

        let done = store
            .transition_delegate(
                "del-1",
                DelegateState::Completed,
                Some("all tests green".into()),
                t3,
            )
            .unwrap();
        assert_eq!(done.state, DelegateState::Completed);
        assert_eq!(done.summary.as_deref(), Some("all tests green"));
        assert_eq!(store.get_delegate("del-1").unwrap(), done);

        // Terminal states reject further transitions.
        for next in [
            DelegateState::Working,
            DelegateState::Failed,
            DelegateState::Cancelled,
        ] {
            assert!(matches!(
                store.transition_delegate("del-1", next, None, t3),
                Err(StoreError::InvalidTransition {
                    from: DelegateState::Completed,
                    ..
                })
            ));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn malformed_json_wrong_schema_and_id_mismatch_fail_closed() {
        let root = temp_root("fw-threads-corrupt");
        let store = ThreadStore::open(&root).unwrap();

        // Malformed JSON
        fs::write(store.threads_dir().join("bad.json"), b"{not valid json").unwrap();
        assert!(matches!(
            store.get_thread("bad"),
            Err(StoreError::Corrupt(_))
        ));
        assert!(matches!(store.list_threads(), Err(StoreError::Corrupt(_))));
        fs::remove_file(store.threads_dir().join("bad.json")).unwrap();

        // Duplicate JSON keys rejected by strict parser
        fs::write(
            store.threads_dir().join("dup.json"),
            br#"{"schema_version":1,"schema_version":1,"thread":{}}"#,
        )
        .unwrap();
        assert!(matches!(
            store.get_thread("dup"),
            Err(StoreError::Corrupt(_))
        ));
        fs::remove_file(store.threads_dir().join("dup.json")).unwrap();

        // Unsupported schema version
        fs::write(
            store.threads_dir().join("v2.json"),
            br#"{"schema_version":2,"thread":{"id":"v2","title":"T","provider":"claude","model":"m","created_at":"2026-12-06T10:00:00Z","updated_at":"2026-12-06T10:00:00Z","messages":[]}}"#,
        )
        .unwrap();
        assert!(matches!(
            store.get_thread("v2"),
            Err(StoreError::Corrupt(_))
        ));
        fs::remove_file(store.threads_dir().join("v2.json")).unwrap();

        // Filename / embedded ID mismatch
        fs::write(
            store.threads_dir().join("real-id.json"),
            br#"{"schema_version":1,"thread":{"id":"other-id","title":"T","provider":"claude","model":"m","created_at":"2026-12-06T10:00:00Z","updated_at":"2026-12-06T10:00:00Z","messages":[]}}"#,
        )
        .unwrap();
        assert!(matches!(
            store.get_thread("real-id"),
            Err(StoreError::Corrupt(_))
        ));
        fs::remove_file(store.threads_dir().join("real-id.json")).unwrap();

        // Unknown field on delegate envelope fails closed
        fs::write(
            store.delegates_dir().join("del-bad.json"),
            br#"{"schema_version":1,"extra":true,"delegate":{"id":"del-bad","parent_thread_id":"p1","provider":"claude","model":"m","worktree":null,"state":"working","summary":null,"updated_at":"2026-12-06T10:00:00Z"}}"#,
        )
        .unwrap();
        assert!(matches!(
            store.get_delegate("del-bad"),
            Err(StoreError::Corrupt(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn open_rejects_redirected_state_dir() {
        let f = RedirectFixture::new("fw-threads-reparse");
        assert!(ThreadStore::open(&f.link).is_err());
        assert!(fs::read_dir(&f.target).unwrap().next().is_none());
    }

    #[test]
    fn message_finish_reason_and_partial_round_trip_and_stay_legacy_compatible() {
        let root = temp_root("fw-threads-partial-status");
        let store = ThreadStore::open(&root).unwrap();
        let now = fixed_time("2026-12-07T19:30:00Z");
        new_thread(&store, "thr_partial");

        // Legacy JSONL line without finish_reason or partial fields.
        let mut log = OpenOptions::new()
            .append(true)
            .open(store.messages_path("thr_partial"))
            .unwrap();
        writeln!(
            log,
            r#"{{"id":"msg_legacy","role":"assistant","content":"legacy complete","created_at":"2026-12-07T19:29:00Z"}}"#
        )
        .unwrap();
        log.sync_all().unwrap();
        drop(log);
        let thread = store.get_thread("thr_partial").unwrap();
        assert_eq!(thread.messages.len(), 1);
        assert_eq!(thread.messages[0].finish_reason, None);
        assert!(!thread.messages[0].partial);

        // Append a token-limited partial reply and an ordinary stop reply.
        let (partial_msg, _) = store
            .append_message(
                "thr_partial",
                NewMessage {
                    id: Some("msg_partial".into()),
                    role: "assistant".into(),
                    content: "Cut off mid-sentence".into(),
                    finish_reason: Some("length".into()),
                    partial: true,
                },
                now,
            )
            .unwrap();
        assert!(partial_msg.partial);
        assert_eq!(partial_msg.finish_reason.as_deref(), Some("length"));

        let (max_tokens_msg, _) = store
            .append_message(
                "thr_partial",
                NewMessage {
                    id: Some("msg_max_tokens".into()),
                    role: "assistant".into(),
                    content: "Also cut off".into(),
                    finish_reason: Some("max_tokens".into()),
                    partial: false,
                },
                now + chrono::Duration::seconds(1),
            )
            .unwrap();
        assert!(max_tokens_msg.partial);
        assert_eq!(max_tokens_msg.finish_reason.as_deref(), Some("max_tokens"));

        let (stop_msg, _) = store
            .append_message(
                "thr_partial",
                NewMessage {
                    id: Some("msg_stop".into()),
                    role: "assistant".into(),
                    content: "Complete reply".into(),
                    finish_reason: Some("stop".into()),
                    partial: false,
                },
                now + chrono::Duration::seconds(2),
            )
            .unwrap();
        assert!(!stop_msg.partial);
        assert_eq!(stop_msg.finish_reason.as_deref(), Some("stop"));

        // Reopen store and verify round-trip across reload.
        drop(store);
        let reopened = ThreadStore::open(&root).unwrap();
        let loaded = reopened.get_thread("thr_partial").unwrap();
        assert_eq!(loaded.messages.len(), 4);
        assert_eq!(loaded.messages[0].id, "msg_legacy");
        assert!(!loaded.messages[0].partial);
        assert_eq!(loaded.messages[0].finish_reason, None);

        assert_eq!(loaded.messages[1].id, "msg_partial");
        assert_eq!(loaded.messages[1].content, "Cut off mid-sentence");
        assert!(loaded.messages[1].partial);
        assert_eq!(loaded.messages[1].finish_reason.as_deref(), Some("length"));

        assert_eq!(loaded.messages[2].id, "msg_max_tokens");
        assert!(loaded.messages[2].partial);
        assert_eq!(loaded.messages[2].finish_reason.as_deref(), Some("max_tokens"));

        assert_eq!(loaded.messages[3].id, "msg_stop");
        assert!(!loaded.messages[3].partial);
        assert_eq!(loaded.messages[3].finish_reason.as_deref(), Some("stop"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_project_id_accepts_valid_and_rejects_traversal_empty_oversized() {
        let max_id = "p".repeat(MAX_PROJECT_ID_LEN);
        for ok in [
            "a",
            "0",
            "fleet-watch",
            "alpha.app",
            "proj_01-alpha.v2",
            max_id.as_str(),
        ] {
            assert!(validate_project_id(ok).is_ok(), "expected ok for {ok}");
        }
        let too_long = "p".repeat(MAX_PROJECT_ID_LEN + 1);
        for bad in [
            "",
            ".",
            "..",
            "../escape",
            "a..b",
            "a/b",
            "a\\b",
            "space here",
            "colon:stream",
            "null\0byte",
            "CON",
            "nul.txt",
            "Com1",
            "LPT9",
            &too_long,
        ] {
            assert!(
                matches!(validate_project_id(bad), Err(StoreError::InvalidInput(_))),
                "expected reject for {bad:?}"
            );
        }
    }

    #[test]
    fn canonical_project_thread_id_is_deterministic_valid_and_collision_free() {
        let clean = canonical_project_thread_id("fleet-watch").unwrap();
        assert_eq!(clean, "proj_fleet-watch");
        assert_eq!(clean, canonical_project_thread_id("fleet-watch").unwrap());
        assert!(validate_id(&clean).is_ok());

        let dotted = canonical_project_thread_id("foo.bar").unwrap();
        let underscored = canonical_project_thread_id("foo_bar").unwrap();
        assert_ne!(dotted, underscored);
        assert!(validate_id(&dotted).is_ok());
        assert!(validate_id(&underscored).is_ok());

        let long_a = format!("{}a", "x".repeat(MAX_PROJECT_ID_LEN - 1));
        let long_b = format!("{}b", "x".repeat(MAX_PROJECT_ID_LEN - 1));
        let id_a = canonical_project_thread_id(&long_a).unwrap();
        let id_b = canonical_project_thread_id(&long_b).unwrap();
        assert_ne!(id_a, id_b);
        assert!(id_a.len() <= MAX_ID_LEN);
        assert!(id_b.len() <= MAX_ID_LEN);
        assert!(validate_id(&id_a).is_ok());
        assert!(validate_id(&id_b).is_ok());
    }

    #[test]
    fn legacy_thread_without_project_id_deserializes_backward_compatibly() {
        let root = temp_root("fw-threads-legacy-no-project-id");
        let store = ThreadStore::open(&root).unwrap();
        let legacy_json = serde_json::json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "thread": {
                "id": "thr_legacy_compat",
                "title": "Pre-project thread",
                "provider": "claude",
                "model": "claude-opus-4-6",
                "created_at": "2026-12-06T10:00:00Z",
                "updated_at": "2026-12-06T10:00:00Z",
                "messages": [{
                    "id": "msg_legacy_1",
                    "role": "assistant",
                    "content": "legacy message",
                    "created_at": "2026-12-06T10:00:00Z"
                }]
            }
        });
        fs::write(
            store.threads_dir().join("thr_legacy_compat.json"),
            serde_json::to_vec(&legacy_json).unwrap(),
        )
        .unwrap();

        let loaded = store.get_thread("thr_legacy_compat").unwrap();
        assert_eq!(loaded.id, "thr_legacy_compat");
        assert_eq!(loaded.project_id, None);
        assert_eq!(loaded.role, None);
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.messages[0].kind, None);
        assert_eq!(loaded.messages[0].metadata, None);

        // Corrupt project_id on disk fails closed.
        let corrupt_json = serde_json::json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "thread": {
                "id": "thr_bad_proj",
                "title": "Bad Project",
                "provider": "claude",
                "model": "claude-opus-4-6",
                "created_at": "2026-12-06T10:00:00Z",
                "updated_at": "2026-12-06T10:00:00Z",
                "messages": [],
                "project_id": "../escape"
            }
        });
        fs::write(
            store.threads_dir().join("thr_bad_proj.json"),
            serde_json::to_vec(&corrupt_json).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            store.get_thread("thr_bad_proj"),
            Err(StoreError::Corrupt(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_project_thread_is_idempotent_and_uses_main_orchestrator() {
        let root = temp_root("fw-threads-ensure-project");
        let store = ThreadStore::open(&root).unwrap();
        let t1 = fixed_time("2026-12-06T10:00:00Z");
        let t2 = fixed_time("2026-12-06T10:05:00Z");

        let created = store
            .ensure_project_thread_at("fleet-watch", Some("Fleet Watch Feed"), t1)
            .unwrap();
        assert_eq!(created.id, "proj_fleet-watch");
        assert_eq!(created.title, "Fleet Watch Feed");
        assert_eq!(created.provider, MAIN_ORCHESTRATOR_PROVIDER);
        assert_eq!(created.role.as_deref(), Some(PROJECT_FEED_ROLE));
        assert_eq!(created.project_id.as_deref(), Some("fleet-watch"));
        assert!(created.messages.is_empty());

        // Second call is idempotent and returns the same canonical thread unchanged.
        let again = store
            .ensure_project_thread_at("fleet-watch", Some("Ignored New Title"), t2)
            .unwrap();
        assert_eq!(again, created);

        // Dotted project IDs work and persist across reopen.
        let dotted = store
            .ensure_project_thread_at("alpha.app", None, t2)
            .unwrap();
        assert_eq!(dotted.project_id.as_deref(), Some("alpha.app"));
        assert_eq!(dotted.title, "Project: alpha.app");
        assert_eq!(dotted.role.as_deref(), Some(PROJECT_FEED_ROLE));

        let reopened = ThreadStore::open(&root).unwrap();
        assert_eq!(reopened.list_threads().unwrap().len(), 3);
        assert_eq!(reopened.get_thread(&created.id).unwrap(), created);
        assert_eq!(reopened.get_thread(&dotted.id).unwrap(), dotted);

        // Invalid project_id is rejected.
        assert!(matches!(
            reopened.ensure_project_thread("../bad", None),
            Err(StoreError::InvalidInput(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn append_project_output_atomically_creates_and_appends() {
        let root = temp_root("fw-threads-append-project-output");
        let store = ThreadStore::open(&root).unwrap();
        let t1 = fixed_time("2026-12-06T10:00:00Z");
        let t2 = fixed_time("2026-12-06T10:05:00Z");

        let (m1, thread1) = store
            .append_project_output_at(
                "fleet-watch",
                "status",
                "Wave 1 gate passed",
                Some(serde_json::json!({"pr": 1383, "pass": true})),
                t1,
            )
            .unwrap();
        assert_eq!(thread1.id, "proj_fleet-watch");
        assert_eq!(thread1.provider, MAIN_ORCHESTRATOR_PROVIDER);
        assert_eq!(thread1.role.as_deref(), Some(PROJECT_FEED_ROLE));
        assert_eq!(thread1.project_id.as_deref(), Some("fleet-watch"));
        assert_eq!(thread1.messages.len(), 1);
        assert_eq!(m1.role, "assistant");
        assert_eq!(m1.kind.as_deref(), Some("status"));
        assert_eq!(
            m1.metadata,
            Some(serde_json::json!({"pr": 1383, "pass": true}))
        );

        let (m2, thread2) = store
            .append_project_output_at("fleet-watch", "result", "Merged cleanly", None, t2)
            .unwrap();
        assert_eq!(thread2.id, thread1.id);
        assert_eq!(thread2.messages.len(), 2);
        assert_eq!(thread2.updated_at, t2.to_rfc3339());
        assert_eq!(m2.kind.as_deref(), Some("result"));
        assert_eq!(m2.metadata, None);

        // Persists across reopen without creating duplicate threads.
        let reopened = ThreadStore::open(&root).unwrap();
        let loaded = reopened.get_thread("proj_fleet-watch").unwrap();
        assert_eq!(loaded.messages, vec![m1, m2]);
        assert_eq!(reopened.list_by_project("fleet-watch", None).unwrap().len(), 1);

        // Validation rejects bad inputs.
        assert!(matches!(
            reopened.append_project_output("../bad", "status", "x", None),
            Err(StoreError::InvalidInput(_))
        ));
        assert!(matches!(
            reopened.append_project_output("fleet-watch", "bad kind!", "x", None),
            Err(StoreError::InvalidInput(_))
        ));
        assert!(matches!(
            reopened.append_project_output("fleet-watch", "status", "", None),
            Err(StoreError::InvalidInput(_))
        ));
        let huge_meta = serde_json::json!({"blob": "x".repeat(MAX_MESSAGE_METADATA_BYTES + 64)});
        assert!(matches!(
            reopened.append_project_output("fleet-watch", "status", "ok", Some(huge_meta)),
            Err(StoreError::InvalidInput(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn list_by_project_isolates_multiple_projects_and_respects_limit() {
        let root = temp_root("fw-threads-list-by-project");
        let store = ThreadStore::open(&root).unwrap();
        let t1 = fixed_time("2026-12-06T10:00:00Z");
        let t2 = fixed_time("2026-12-06T10:05:00Z");
        let t3 = fixed_time("2026-12-06T10:10:00Z");
        let t4 = fixed_time("2026-12-06T10:15:00Z");

        // Unscoped thread (project_id: None)
        store
            .create_thread(
                CreateThreadRequest {
                    id: Some("thr_unscoped".into()),
                    title: "General".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                t1,
            )
            .unwrap();

        // Project A: canonical feed + manual thread
        store
            .ensure_project_thread_at("proj-a", Some("Proj A Feed"), t2)
            .unwrap();
        store
            .create_thread(
                CreateThreadRequest {
                    id: Some("thr_a_extra".into()),
                    title: "Proj A Deep Dive".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    project_id: Some("proj-a".into()),
                },
                t4,
            )
            .unwrap();

        // Project B: canonical feed via append_project_output
        store
            .append_project_output_at("proj-b", "update", "Proj B update", None, t3)
            .unwrap();

        let proj_a = store.list_by_project("proj-a", None).unwrap();
        let proj_a_ids: Vec<&str> = proj_a.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(proj_a_ids, vec!["thr_a_extra", "proj_proj-a"]);

        let proj_a_limited = store.list_by_project("proj-a", Some(1)).unwrap();
        assert_eq!(proj_a_limited.len(), 1);
        assert_eq!(proj_a_limited[0].id, "thr_a_extra");

        let proj_b = store.list_by_project("proj-b", None).unwrap();
        assert_eq!(proj_b.len(), 1);
        assert_eq!(proj_b[0].id, "proj_proj-b");
        assert_eq!(proj_b[0].project_id.as_deref(), Some("proj-b"));

        assert!(store.list_by_project("proj-none", None).unwrap().is_empty());
        assert!(matches!(
            store.list_by_project("../bad", None),
            Err(StoreError::InvalidInput(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tail_page_seeks_from_eof_across_multi_chunk_jsonl_and_walks_without_gaps() {
        const MESSAGE_COUNT: usize = 36;
        const MEDIUM_PAYLOAD_BYTES: usize = 2 * 1024;
        const OVERSIZED_CHUNK_PAYLOAD_BYTES: usize = TAIL_SEEK_CHUNK_BYTES + 4 * 1024;
        const SMALL_PAGE_MAX_BYTES: usize = 5 * 1024;
        const LARGE_PAGE_MAX_BYTES: usize = TAIL_SEEK_CHUNK_BYTES + 8 * 1024;
        const OVERSIZED_MSG_INDEX: usize = 12;

        let root = temp_root("fw-threads-reverse-tail-multi");
        let store = ThreadStore::open(&root).unwrap();
        let base = fixed_time("2026-12-09T10:00:00Z");
        store
            .create_thread(
                NewThread {
                    id: Some("thr_tail_multi".into()),
                    title: "Multi-chunk tail seek".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                base,
            )
            .unwrap();

        for idx in 0..MESSAGE_COUNT {
            let payload_len = if idx == OVERSIZED_MSG_INDEX {
                OVERSIZED_CHUNK_PAYLOAD_BYTES
            } else {
                MEDIUM_PAYLOAD_BYTES
            };
            let content = format!("entry-{idx:02}-{}", "a".repeat(payload_len));
            let ts = base + chrono::Duration::seconds(idx as i64 + 1);
            store
                .append_message(
                    "thr_tail_multi",
                    NewMessage {
                        id: Some(format!("msg_{idx:02}")),
                        role: if idx % 2 == 0 { "user" } else { "assistant" }.into(),
                        content,
                        finish_reason: None,
                        partial: false,
                    },
                    ts,
                )
                .unwrap();
        }

        let log_len = fs::metadata(store.messages_path("thr_tail_multi"))
            .unwrap()
            .len();
        assert!(
            log_len > (TAIL_SEEK_CHUNK_BYTES as u64) * 4,
            "fixture log must span multiple 16 KiB chunks, got {log_len} bytes"
        );

        // Cold newest-page read must seek from EOF and scan strictly less than the full log.
        let newest = store
            .get_thread_tail_page("thr_tail_multi", SMALL_PAGE_MAX_BYTES, None)
            .unwrap();
        assert!(newest.has_more);
        assert!(
            newest.bytes_scanned < log_len,
            "expected bounded EOF scan (< {log_len}), scanned {} bytes",
            newest.bytes_scanned
        );
        assert!(
            newest.bytes_scanned <= TAIL_SEEK_CHUNK_BYTES as u64,
            "newest small page should finish within one 16 KiB chunk, scanned {}",
            newest.bytes_scanned
        );
        assert_eq!(newest.thread.messages.len(), 2);
        assert_eq!(newest.thread.messages[0].id, "msg_34");
        assert_eq!(newest.thread.messages[1].id, "msg_35");
        assert_eq!(newest.oldest_message_id.as_deref(), Some("msg_34"));
        assert!(newest.page_bytes <= SMALL_PAGE_MAX_BYTES);

        // Walk backward all the way to BOF across chunk boundaries and the >16 KiB message.
        let full = store.get_thread("thr_tail_multi").unwrap();
        let mut collected_rev_pages: Vec<Vec<ThreadMessage>> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = store
                .get_thread_tail_page(
                    "thr_tail_multi",
                    LARGE_PAGE_MAX_BYTES,
                    cursor.as_deref(),
                )
                .unwrap();
            assert!(page.page_bytes <= LARGE_PAGE_MAX_BYTES);
            assert!(!page.thread.messages.is_empty());
            let next_cursor = page.oldest_message_id.clone();
            let has_more = page.has_more;
            collected_rev_pages.push(page.thread.messages);
            if !has_more {
                break;
            }
            cursor = next_cursor;
        }
        collected_rev_pages.reverse();
        let reconstructed: Vec<ThreadMessage> = collected_rev_pages.into_iter().flatten().collect();
        assert_eq!(reconstructed, full.messages);

        // Requesting before the very first message yields an empty page with has_more=false.
        let before_first = store
            .get_thread_tail_page("thr_tail_multi", SMALL_PAGE_MAX_BYTES, Some("msg_00"))
            .unwrap();
        assert!(before_first.thread.messages.is_empty());
        assert!(!before_first.has_more);
        assert_eq!(before_first.oldest_message_id, None);
        assert_eq!(before_first.page_bytes, 0);

        // Error boundaries: zero max_bytes, oversized single message, unknown cursor.
        assert!(matches!(
            store.get_thread_tail_page("thr_tail_multi", 0, None),
            Err(StoreError::InvalidInput(_))
        ));
        assert!(matches!(
            store.get_thread_tail_page("thr_tail_multi", 16, None),
            Err(StoreError::InvalidInput(_))
        ));
        assert!(matches!(
            store.get_thread_tail_page("thr_tail_multi", SMALL_PAGE_MAX_BYTES, Some("msg_missing")),
            Err(StoreError::NotFound(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tail_page_handles_partial_eof_uncommitted_corrupt_tail_and_legacy_inline_threads() {
        const PAGE_BUDGET_BYTES: usize = 8 * 1024;
        let root = temp_root("fw-threads-reverse-tail-recovery");
        let store = ThreadStore::open(&root).unwrap();
        let base = fixed_time("2026-12-09T11:00:00Z");
        store
            .create_thread(
                NewThread {
                    id: Some("thr_rec".into()),
                    title: "Recovery parity".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                base,
            )
            .unwrap();
        for idx in 0..3 {
            let ts = base + chrono::Duration::seconds(idx as i64 + 1);
            store
                .append_message(
                    "thr_rec",
                    NewMessage {
                        id: Some(format!("msg_{idx}")),
                        role: "user".into(),
                        content: format!("hello-{idx}"),
                        finish_reason: None,
                        partial: false,
                    },
                    ts,
                )
                .unwrap();
        }

        // 1. Trailing unterminated partial line after a crash is ignored cleanly.
        let log_path = store.messages_path("thr_rec");
        let clean_log_bytes = fs::read(&log_path).unwrap();
        {
            let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
            f.write_all(br#"{"id":"msg_partial","role":"user""#).unwrap();
        }
        let page = store
            .get_thread_tail_page("thr_rec", PAGE_BUDGET_BYTES, None)
            .unwrap();
        let ids: Vec<&str> = page.thread.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["msg_0", "msg_1", "msg_2"]);
        assert!(!page.has_more);

        // 2. Single corrupt uncommitted newline-terminated tail line recovers via full fallback.
        fs::write(&log_path, &clean_log_bytes).unwrap();
        {
            let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
            f.write_all(b"{corrupt_uncommitted_line}\n").unwrap();
        }
        let recovered = store
            .get_thread_tail_page("thr_rec", PAGE_BUDGET_BYTES, None)
            .unwrap();
        let full = store.get_thread("thr_rec").unwrap();
        assert_eq!(recovered.thread.messages, full.messages);

        // 3. Corrupt line followed by another line fails closed identically to get_thread.
        {
            let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
            f.write_all(b"{second_corrupt_line}\n").unwrap();
        }
        assert!(matches!(
            store.get_thread_tail_page("thr_rec", PAGE_BUDGET_BYTES, None),
            Err(StoreError::Corrupt(_))
        ));

        // 4. Legacy inline thread (message_count = None) slices cleanly from tail.
        let legacy_path = store.threads_dir().join("thr_legacy_tail.json");
        let legacy_json = serde_json::json!({
            "schema_version": STORE_SCHEMA_VERSION,
            "thread": {
                "id": "thr_legacy_tail",
                "title": "Legacy inline",
                "provider": "claude",
                "model": "claude-opus-4-6",
                "created_at": base.to_rfc3339(),
                "updated_at": base.to_rfc3339(),
                "messages": [
                    {
                        "id": "leg_0",
                        "role": "user",
                        "content": "legacy-zero",
                        "created_at": base.to_rfc3339()
                    },
                    {
                        "id": "leg_1",
                        "role": "assistant",
                        "content": "legacy-one",
                        "created_at": (base + chrono::Duration::seconds(1)).to_rfc3339()
                    }
                ]
            }
        });
        fs::write(&legacy_path, serde_json::to_vec(&legacy_json).unwrap()).unwrap();
        let legacy_page = store
            .get_thread_tail_page("thr_legacy_tail", PAGE_BUDGET_BYTES, None)
            .unwrap();
        assert_eq!(legacy_page.thread.messages.len(), 2);
        assert_eq!(legacy_page.oldest_message_id.as_deref(), Some("leg_0"));
        assert!(!legacy_page.has_more);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn compact_settled_delegate_preview_preserves_failed_diagnostics_and_compacts_settled() {
        const LONG_SUMMARY_REPEAT: usize = 600;
        const TINY_MAX_CHARS: usize = 10;
        const SUB_ELLIPSIS_MAX_CHARS: usize = 2;

        let make_delegate = |state: DelegateState, summary: Option<String>| DelegateRun {
            restart_continuation: None,
            id: "del_preview_test".into(),
            parent_thread_id: "thr_parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            worktree: None,
            state,
            summary,
            updated_at: "2026-12-09T12:00:00Z".into(),
        };

        // 1. Completed delegate with long ASCII summary is compacted to <= SETTLED_PREVIEW_MAX_CHARS.
        let completed_long = make_delegate(
            DelegateState::Completed,
            Some(format!("Summary: {}", "x".repeat(LONG_SUMMARY_REPEAT))),
        );
        let compacted = compact_settled_delegate_preview(&completed_long, SETTLED_PREVIEW_MAX_CHARS);
        let text = compacted.summary.as_deref().unwrap();
        assert!(text.chars().count() <= SETTLED_PREVIEW_MAX_CHARS);
        assert!(text.ends_with(COMPACTED_PREVIEW_ELLIPSIS));
        // Idempotent when applied again.
        assert_eq!(
            compact_settled_delegate_preview(&compacted, SETTLED_PREVIEW_MAX_CHARS),
            compacted
        );

        // 2. Cancelled delegate with multi-byte UTF-8 summary compacts cleanly without splitting chars.
        let utf8_summary = "日本語テスト🚀—".repeat(80);
        let cancelled_utf8 = make_delegate(DelegateState::Cancelled, Some(utf8_summary));
        let compacted_utf8 =
            compact_settled_delegate_preview(&cancelled_utf8, SETTLED_PREVIEW_MAX_CHARS);
        let utf8_text = compacted_utf8.summary.as_deref().unwrap();
        assert!(utf8_text.chars().count() <= SETTLED_PREVIEW_MAX_CHARS);
        assert!(utf8_text.ends_with(COMPACTED_PREVIEW_ELLIPSIS));

        // 3. Short settled summary and None summary stay untouched.
        let short_completed = make_delegate(DelegateState::Completed, Some("Done cleanly.".into()));
        assert_eq!(
            compact_settled_delegate_preview(&short_completed, SETTLED_PREVIEW_MAX_CHARS),
            short_completed
        );
        let none_completed = make_delegate(DelegateState::Completed, None);
        assert_eq!(
            compact_settled_delegate_preview(&none_completed, SETTLED_PREVIEW_MAX_CHARS),
            none_completed
        );

        // 4. Tiny and zero max_chars bounds on Completed.
        let tiny = compact_settled_delegate_preview(&completed_long, SUB_ELLIPSIS_MAX_CHARS);
        assert_eq!(
            tiny.summary.as_deref().unwrap().chars().count(),
            SUB_ELLIPSIS_MAX_CHARS
        );
        let zero = compact_settled_delegate_preview(&completed_long, 0);
        assert_eq!(zero.summary.as_deref(), Some(""));

        // 5. CRITICAL INVARIANT (#48506): DelegateState::Failed diagnostics are NEVER truncated!
        let full_error = format!(
            "FATAL: build failed at crate::threads:42\n{}",
            "backtrace frame -> ".repeat(250)
        );
        let failed = make_delegate(DelegateState::Failed, Some(full_error.clone()));
        for limit in [SETTLED_PREVIEW_MAX_CHARS, TINY_MAX_CHARS, 0] {
            let kept = compact_settled_delegate_preview(&failed, limit);
            assert_eq!(
                kept.summary.as_deref(),
                Some(full_error.as_str()),
                "Failed delegate diagnostics must NEVER be truncated at limit={limit}"
            );
        }

        // 6. Non-settled runs (Starting, Working) are not truncated.
        for active_state in [DelegateState::Starting, DelegateState::Working] {
            let active = make_delegate(active_state, Some("w".repeat(LONG_SUMMARY_REPEAT)));
            assert_eq!(
                compact_settled_delegate_preview(&active, SETTLED_PREVIEW_MAX_CHARS),
                active
            );
        }
    }

    #[test]
    fn wake_lane_sorting_and_unread_steer_reopening_are_deterministic() {
        let mut queue = vec![
            WakeQueueItem {
                id: "u_early".into(),
                lane: WakeLane::UserMessage,
                requested_at_ms: 100,
                sequence: 1,
                run_id: None,
                state: WakeDeliveryState::Pending,
            },
            WakeQueueItem {
                id: "w_late".into(),
                lane: WakeLane::WakeNotification,
                requested_at_ms: 250,
                sequence: 5,
                run_id: None,
                state: WakeDeliveryState::Pending,
            },
            WakeQueueItem {
                id: "d_tie_b".into(),
                lane: WakeLane::DelegatedCompletion,
                requested_at_ms: 200,
                sequence: 4,
                run_id: Some("del_b".into()),
                state: WakeDeliveryState::SteeredQueued,
            },
            WakeQueueItem {
                id: "d_tie_a".into(),
                lane: WakeLane::DelegatedCompletion,
                requested_at_ms: 200,
                sequence: 3,
                run_id: Some("del_a".into()),
                state: WakeDeliveryState::SteeredQueued,
            },
            WakeQueueItem {
                id: "w_early".into(),
                lane: WakeLane::WakeNotification,
                requested_at_ms: 150,
                sequence: 2,
                run_id: None,
                state: WakeDeliveryState::Consumed,
            },
            WakeQueueItem {
                id: "u_same_ts_b".into(),
                lane: WakeLane::UserMessage,
                requested_at_ms: 100,
                sequence: 1,
                run_id: None,
                state: WakeDeliveryState::Interrupted,
            },
        ];

        sort_wake_queue(&mut queue);

        // DelegatedCompletion drains before WakeNotification before UserMessage,
        // even when UserMessage had an earlier timestamp.
        let ordered_ids: Vec<&str> = queue.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(
            ordered_ids,
            vec![
                "d_tie_a",
                "d_tie_b",
                "w_early",
                "w_late",
                "u_early",
                "u_same_ts_b",
            ]
        );
        assert!(WakeLane::DelegatedCompletion < WakeLane::WakeNotification);
        assert!(WakeLane::WakeNotification < WakeLane::UserMessage);

        // Unread SteeredQueued wakes are atomically reopened to Pending at turn end.
        let reopened = reopen_unread_steered_wakes(&mut queue);
        assert_eq!(reopened, 2);
        assert_eq!(queue[0].state, WakeDeliveryState::Pending);
        assert_eq!(queue[1].state, WakeDeliveryState::Pending);
        assert_eq!(queue[2].state, WakeDeliveryState::Consumed);
        assert_eq!(queue[5].state, WakeDeliveryState::Interrupted);
        assert_eq!(reopen_unread_steered_wakes(&mut queue), 0);
    }

    #[test]
    fn run_message_index_groups_messages_in_linear_pass_with_direct_lookup() {
        const TOTAL_RUNS: usize = 250;
        const MESSAGES_PER_RUN: usize = 4;

        let mut messages = Vec::with_capacity(TOTAL_RUNS * MESSAGES_PER_RUN + 3);
        for step in 0..MESSAGES_PER_RUN {
            for run_idx in 0..TOTAL_RUNS {
                let run_id = format!("del_{run_idx:04}");
                // Mix `run_id` primary key and `delegate_id` fallback key.
                let metadata = if run_idx % 2 == 0 {
                    serde_json::json!({"run_id": run_id, "step": step})
                } else {
                    serde_json::json!({"delegate_id": run_id, "step": step})
                };
                messages.push(ThreadMessage {
                    id: format!("msg_{run_idx:04}_{step}"),
                    role: "delegate".into(),
                    content: format!("output {step}"),
                    created_at: "2026-12-09T12:00:00Z".into(),
                    finish_reason: None,
                    partial: false,
                    kind: None,
                    metadata: Some(metadata),
                });
            }
        }
        // Messages with no metadata, empty run_id, or run_id taking precedence over delegate_id.
        messages.push(ThreadMessage {
            id: "msg_no_meta".into(),
            role: "user".into(),
            content: "plain user message".into(),
            created_at: "2026-12-09T12:00:01Z".into(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: None,
        });
        messages.push(ThreadMessage {
            id: "msg_empty_run".into(),
            role: "delegate".into(),
            content: "ignored".into(),
            created_at: "2026-12-09T12:00:02Z".into(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: Some(serde_json::json!({"run_id": ""})),
        });
        messages.push(ThreadMessage {
            id: "msg_precedence".into(),
            role: "delegate".into(),
            content: "prefers run_id".into(),
            created_at: "2026-12-09T12:00:03Z".into(),
            finish_reason: None,
            partial: false,
            kind: None,
            metadata: Some(serde_json::json!({
                "run_id": "del_primary",
                "delegate_id": "del_secondary"
            })),
        });

        let index = RunMessageIndex::from_messages(&messages);
        assert_eq!(index.run_count(), TOTAL_RUNS + 1);
        assert!(index.has_messages_for_run("del_0000"));
        assert!(index.has_messages_for_run("del_0249"));
        assert!(index.has_messages_for_run("del_primary"));
        assert!(!index.has_messages_for_run("del_secondary"));
        assert!(!index.has_messages_for_run("del_missing"));
        assert!(index.messages_for_run("del_missing").is_empty());
        assert_eq!(index.latest_for_run("del_missing"), None);

        // Chronological order per run is preserved across all 250 runs (1,000 messages).
        for run_idx in [0usize, 1, 127, 249] {
            let run_id = format!("del_{run_idx:04}");
            let grouped = index.messages_for_run(&run_id);
            assert_eq!(grouped.len(), MESSAGES_PER_RUN);
            let ids: Vec<&str> = grouped.iter().map(|m| m.id.as_str()).collect();
            assert_eq!(
                ids,
                vec![
                    format!("msg_{run_idx:04}_0"),
                    format!("msg_{run_idx:04}_1"),
                    format!("msg_{run_idx:04}_2"),
                    format!("msg_{run_idx:04}_3"),
                ]
            );
            assert_eq!(
                index.latest_for_run(&run_id).map(|m| m.id.as_str()),
                Some(format!("msg_{run_idx:04}_3").as_str())
            );
        }

        // Convenience HashMap helper matches RunMessageIndex.
        let map = group_messages_by_run_id(&messages);
        assert_eq!(map.len(), TOTAL_RUNS + 1);
        assert_eq!(map["del_primary"].len(), 1);
        assert_eq!(map["del_primary"][0].id, "msg_precedence");
    }
}
