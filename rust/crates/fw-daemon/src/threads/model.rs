#![forbid(unsafe_code)]

use fw_contract::delegation_contract::{
    CapabilityGrant, ExecutionRole, MAX_DELEGATION_DEPTH, ResultReceipt, TaskPacket,
};
use fw_contract::work::DelegateCheckpoint;
use crate::context_policy::ContextPolicy;
use serde::{Deserialize, Serialize};
use std::{fmt, io};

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
/// Upper bound on a single persisted thread bookmark file (`.json`, `.md`, or custom `.md`) (64 KiB).
pub const MAX_BOOKMARK_FILE_BYTES: usize = 64 * 1024;
/// Upper bound on an optional bookmark next-step note (4 KiB).
pub const MAX_BOOKMARK_NEXT_STEP_BYTES: usize = 4 * 1024;
/// Maximum items in any bookmark list field (`active_goals`, `pending_tasks`, `open_files`, `key_decisions`).
pub const MAX_BOOKMARK_LIST_ITEMS: usize = 32;
/// Maximum byte length of a single bookmark list item (1 KiB).
pub const MAX_BOOKMARK_ITEM_BYTES: usize = 1024;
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
/// Leave routing open until dispatch chooses a concrete target.
pub const MAIN_CONSOLE_PROVIDER: &str = "auto";
/// Auto is a valid nonempty model identifier.
pub const MAIN_CONSOLE_MODEL: &str = "auto";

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

pub(super) const SESSIONS_DIR: &str = "sessions";
pub(super) const THREADS_DIR: &str = "threads";
pub(super) const DELEGATES_DIR: &str = "delegates";
pub(super) const CLEAR_EVENTS_DIR: &str = "clear-events";
pub(super) const BOOKMARKS_DIR: &str = "bookmarks";

/// Allowed message roles within a thread.
pub const VALID_MESSAGE_ROLES: [&str; 4] = ["user", "assistant", "system", "delegate"];

/// Windows reserved device names that must never be used as file stems.
pub(super) const WINDOWS_RESERVED_NAMES: [&str; 22] = [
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
    Blocked,
    NoChange,
    Failed,
    Cancelled,
    /// Ended at a context checkpoint. A fresh run carries the task on.
    Continued,
}

impl DelegateState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Blocked => "blocked",
            Self::NoChange => "no_change",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Continued => "continued",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Starting | Self::Working)
    }

    pub(crate) fn succeeded(self) -> bool {
        matches!(self, Self::Completed | Self::NoChange)
    }

    /// A blocked worker delivered a report even though the task did not succeed.
    pub(crate) fn has_reply(self) -> bool {
        self.succeeded() || matches!(self, Self::Blocked | Self::Continued)
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Starting => next == Self::Working || next.is_terminal(),
            Self::Working => next.is_terminal(),
            // Only while its fresh run has not started yet.
            Self::Continued => matches!(next, Self::Blocked | Self::Cancelled),
            Self::Completed | Self::Blocked | Self::NoChange | Self::Failed | Self::Cancelled => false,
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

/// The saved permission ceiling as callers see it. `supervised` limits a headless
/// CLI only when `permission_ceiling_user_selected` is true. A missing or invalid
/// saved ceiling reads as `read_only` and not selected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadCeiling {
    pub permission_ceiling: String,
    #[serde(default)]
    pub permission_ceiling_user_selected: bool,
}

impl ThreadCeiling {
    pub(crate) fn new(mode: crate::runner::PermissionMode, user_selected: bool) -> Self {
        Self {
            permission_ceiling: mode.as_str().to_owned(),
            permission_ceiling_user_selected: user_selected,
        }
    }

    /// The ceiling every new thread starts with.
    pub(crate) fn unset() -> Self {
        Self::new(crate::runner::PermissionMode::Supervised, false)
    }
}

impl std::ops::Deref for ThreadCeiling {
    type Target = str;

    fn deref(&self) -> &str {
        &self.permission_ceiling
    }
}

/// Persistent standalone conversation thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadRecord {
    #[serde(skip)]
    pub(crate) pending_title: bool,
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
    #[serde(flatten)]
    pub permission_ceiling: Option<ThreadCeiling>,
    /// The saved reasoning effort. None uses the provider or model default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settled: bool,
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

/// Changes to a thread's routing, display and organization metadata.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadPatch {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub permission_ceiling: Option<String>,
    /// Omitted keeps the saved level. Null or "" clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::toggles::deserialize_double_option"
    )]
    pub effort: Option<Option<String>>,
    pub title: Option<String>,
    pub pinned: Option<bool>,
    pub settled: Option<bool>,
    pub starred: Option<bool>,
    pub archived: Option<bool>,
}

impl ThreadPatch {
    /// Whether this changes how prompts run, which an external thread's owner controls.
    pub(crate) fn changes_route(&self) -> bool {
        self.provider.is_some()
            || self.model.is_some()
            || self.permission_ceiling.is_some()
            || self.effort.is_some()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThreadPreferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) effort: Option<String>,
    pub(super) title: Option<String>,
    pub(super) pinned: bool,
    pub(super) starred: bool,
    pub(super) archived: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) settled_override: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) snoozed_until_ms: Option<i64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_continuation: Option<crate::restart_continuation::ContinuationPlan>,
    /// Server-assigned role. A delegated run is always a worker; the field is
    /// stored so that a restart or rename can never turn it into an orchestrator.
    #[serde(default)]
    pub execution_role: ExecutionRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    /// Records written before lineage existed are direct orchestrator children.
    #[serde(default = "legacy_delegation_depth")]
    pub delegation_depth: u8,
    #[serde(default)]
    pub capability_grant: CapabilityGrant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_packet: Option<TaskPacket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_receipt: Option<ResultReceipt>,
    /// Digest of the original keyed prompt, retained beyond journal expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<DelegateCheckpoint>,
}

/// Depth given to delegate records stored before lineage was tracked. Every
/// such record was started by the orchestrator, so it sits at the depth limit
/// and may not delegate further.
pub(crate) const fn legacy_delegation_depth() -> u8 {
    MAX_DELEGATION_DEPTH
}

/// Verified lineage attached to a delegate when it is created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegateLineage {
    pub prompt_fingerprint: Option<String>,
    pub seat_id: Option<String>,
    /// `None` uses the new run's id as the root task.
    pub root_task_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub delegation_depth: u8,
    pub capability_grant: CapabilityGrant,
    pub task_packet: Option<TaskPacket>,
    /// Set when the run starts from another run's checkpoint.
    pub checkpoint: Option<DelegateCheckpoint>,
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
pub(super) struct StoredThreadBody {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pending_title: bool,
    pub(super) id: String,
    pub(super) title: String,
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) created_at: String,
    pub(super) updated_at: String,
    pub(super) messages: Vec<ThreadMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) role: Option<String>,
}

impl From<&ThreadRecord> for StoredThreadBody {
    fn from(thread: &ThreadRecord) -> Self {
        Self {
            pending_title: thread.pending_title,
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
pub(super) struct StoredThread {
    pub(super) schema_version: u8,
    pub(super) thread: StoredThreadBody,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) message_count: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredPermissionCeiling {
    pub(super) schema_version: u8,
    pub(super) permission_ceiling: String,
    /// Set when a user chose `supervised`, which is also the value every new thread
    /// starts with. Other values can only come from a choice, so they need no marker.
    /// Rollback note: older builds enforce `deny_unknown_fields` on this file, so threads
    /// explicitly set to `supervised` fail closed until re-selected after rolling back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) user_selected: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredClearEvents {
    pub(super) schema_version: u8,
    pub(super) thread_id: String,
    pub(super) clear_events: Vec<ThreadClearEvent>,
}

/// Durable request to cancel a delegate, written before any process is signalled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelIntent {
    pub cancel_requested_at: String,
    pub reason: String,
}

/// On-disk legacy-compatible delegate states (matching base `bb4a0497`).
/// `DelegateState::Continued` is stored on disk as `Blocked` with envelope `continued: true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StoredDelegateState {
    Starting,
    Working,
    Completed,
    Blocked,
    NoChange,
    Failed,
    Cancelled,
}

impl From<DelegateState> for StoredDelegateState {
    fn from(state: DelegateState) -> Self {
        match state {
            DelegateState::Starting => Self::Starting,
            DelegateState::Working => Self::Working,
            DelegateState::Completed => Self::Completed,
            DelegateState::Blocked | DelegateState::Continued => Self::Blocked,
            DelegateState::NoChange => Self::NoChange,
            DelegateState::Failed => Self::Failed,
            DelegateState::Cancelled => Self::Cancelled,
        }
    }
}

impl StoredDelegateState {
    pub(super) fn into_delegate_state(self, continued: bool) -> Result<DelegateState, StoreError> {
        if continued {
            if self != Self::Blocked {
                return Err(StoreError::Corrupt(
                    "continued envelope requires blocked on-disk state".into(),
                ));
            }
            return Ok(DelegateState::Continued);
        }
        Ok(match self {
            Self::Starting => DelegateState::Starting,
            Self::Working => DelegateState::Working,
            Self::Completed => DelegateState::Completed,
            Self::Blocked => DelegateState::Blocked,
            Self::NoChange => DelegateState::NoChange,
            Self::Failed => DelegateState::Failed,
            Self::Cancelled => DelegateState::Cancelled,
        })
    }
}

/// On-disk delegate body matching base `bb4a0497`'s `#[serde(deny_unknown_fields)]`
/// `DelegateRun` (no `checkpoint` field and only legacy `StoredDelegateState` variants)
/// so rollback to an older binary remains readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredDelegateBody {
    pub(super) id: String,
    pub(super) parent_thread_id: String,
    pub(super) provider: String,
    pub(super) model: String,
    #[serde(default)]
    pub(super) worktree: Option<String>,
    pub(super) state: StoredDelegateState,
    #[serde(default)]
    pub(super) summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) started_at: Option<String>,
    pub(super) updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) restart_continuation: Option<crate::restart_continuation::ContinuationPlan>,
    #[serde(default)]
    pub(super) execution_role: ExecutionRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) seat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) root_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parent_run_id: Option<String>,
    #[serde(default = "legacy_delegation_depth")]
    pub(super) delegation_depth: u8,
    #[serde(default)]
    pub(super) capability_grant: CapabilityGrant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_packet: Option<TaskPacket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) result_receipt: Option<ResultReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) prompt_fingerprint: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct StoredDelegate {
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) pending_delivery: bool,
    // Envelope-level so binaries without these fields still read the run on rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cancel_intent: Option<CancelIntent>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) continued: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) checkpoint: Option<DelegateCheckpoint>,
    pub(super) schema_version: u8,
    pub(super) delegate: StoredDelegateBody,
}

impl StoredDelegate {
    pub(super) fn from_run(
        run: &DelegateRun,
        pending_delivery: bool,
        cancel_intent: Option<CancelIntent>,
    ) -> Self {
        Self {
            pending_delivery,
            cancel_intent,
            continued: run.state == DelegateState::Continued,
            checkpoint: run.checkpoint.clone(),
            schema_version: STORE_SCHEMA_VERSION,
            delegate: StoredDelegateBody {
                id: run.id.clone(),
                parent_thread_id: run.parent_thread_id.clone(),
                provider: run.provider.clone(),
                model: run.model.clone(),
                worktree: run.worktree.clone(),
                state: StoredDelegateState::from(run.state),
                summary: run.summary.clone(),
                started_at: run.started_at.clone(),
                updated_at: run.updated_at.clone(),
                restart_continuation: run.restart_continuation.clone(),
                execution_role: run.execution_role,
                seat_id: run.seat_id.clone(),
                root_task_id: run.root_task_id.clone(),
                parent_run_id: run.parent_run_id.clone(),
                delegation_depth: run.delegation_depth,
                capability_grant: run.capability_grant,
                task_packet: run.task_packet.clone(),
                result_receipt: run.result_receipt.clone(),
                prompt_fingerprint: run.prompt_fingerprint.clone(),
            },
        }
    }

    pub(super) fn into_loaded(self) -> Result<LoadedDelegate, StoreError> {
        let state = self.delegate.state.into_delegate_state(self.continued)?;
        let body = self.delegate;
        Ok(LoadedDelegate {
            pending_delivery: self.pending_delivery,
            cancel_intent: self.cancel_intent,
            delegate: DelegateRun {
                id: body.id,
                parent_thread_id: body.parent_thread_id,
                provider: body.provider,
                model: body.model,
                worktree: body.worktree,
                state,
                summary: body.summary,
                started_at: body.started_at,
                updated_at: body.updated_at,
                restart_continuation: body.restart_continuation,
                execution_role: body.execution_role,
                seat_id: body.seat_id,
                root_task_id: body.root_task_id,
                parent_run_id: body.parent_run_id,
                delegation_depth: body.delegation_depth,
                capability_grant: body.capability_grant,
                task_packet: body.task_packet,
                result_receipt: body.result_receipt,
                prompt_fingerprint: body.prompt_fingerprint,
                checkpoint: self.checkpoint,
            },
        })
    }
}

/// Decoded delegate envelope projected into memory.
#[derive(Debug)]
pub(super) struct LoadedDelegate {
    pub(super) pending_delivery: bool,
    pub(super) cancel_intent: Option<CancelIntent>,
    pub(super) delegate: DelegateRun,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredContextPolicy {
    pub(super) schema_version: u8,
    pub(super) context_policy: ContextPolicy,
}
