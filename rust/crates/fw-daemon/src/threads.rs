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

mod auto_clear;
pub mod bookmark;
mod cancel_intent;
mod clear;
mod continuation_gate;
mod dedup;
mod delegate_index;
mod delegate_lineage;
mod delegates;
pub(crate) mod project_assignment;
mod handoff;
pub mod key;
pub mod profile;
pub use key::ThreadKey;
mod log_io;
mod listing;
mod verified_log;
mod model;
mod restart;
mod restart_lineage;
mod scheduled;
mod permission_ceiling;
mod store;
pub(crate) use store::MigratedProfileSnapshot;
#[cfg(test)]
pub(crate) use store::{V3_MAX_PROFILES_OVERRIDE, V3_UPGRADE_FAIL_AT, V3UpgradeFailAt};
pub(crate) mod structured_output;
mod patch;
mod tail;
mod tool_calls;
mod validation;
pub(crate) use validation::validate_title;
mod wake;

#[cfg(test)]
mod tests;

pub use dedup::{
    IdleDispatchMode, MAX_TRACKED_REQUEST_IDS, REQUEST_ID_DEDUP_TTL_SECS, SubmissionDeduplicator,
};
pub(crate) use auto_clear::PendingClear;
pub(crate) use handoff::redact_portable;
pub(crate) use delegate_index::{DelegateIndex, DelegateKey};
pub(crate) use model::CancelIntent;
pub(crate) use listing::ThreadMetadata;
pub use model::{
    CreateThreadRequest, DelegateLineage, DelegateRun, DelegateState, MAIN_CONSOLE_MODEL, MAIN_CONSOLE_PROVIDER,
    MAIN_CONSOLE_ROLE, MAIN_CONSOLE_THREAD_ID, MAIN_CONSOLE_THREAD_TITLE,
    MAIN_ORCHESTRATOR_PROVIDER, MAX_BOOKMARK_FILE_BYTES, MAX_BOOKMARK_ITEM_BYTES,
    MAX_BOOKMARK_LIST_ITEMS, MAX_BOOKMARK_NEXT_STEP_BYTES, MAX_CLEAR_EVENTS,
    MAX_CLEAR_EVENTS_FILE_BYTES,
    MAX_DELEGATE_FILE_BYTES, MAX_ID_LEN, MAX_MESSAGE_CONTENT_BYTES, MAX_MESSAGE_METADATA_BYTES,
    MAX_MODEL_LEN, MAX_OUTPUT_KIND_LEN, MAX_PROJECT_ID_LEN, MAX_SUMMARY_BYTES,
    MAX_THREAD_FILE_BYTES, MAX_THREAD_LOG_BYTES, MAX_TITLE_LEN, NewDelegate, NewMessage, NewThread,
    PROJECT_FEED_MODEL, PROJECT_FEED_ROLE, SETTLED_PREVIEW_MAX_CHARS, STORE_SCHEMA_VERSION,
    StoreError, TAIL_SEEK_CHUNK_BYTES, ThreadCeiling, ThreadClearEvent, ThreadMessage, ThreadPatch, ThreadRecord,
    ThreadTailPage, VALID_MESSAGE_ROLES, is_main_console, is_main_console_id,
};
pub use scheduled::{
    SCHEDULED_WORK_ROLE, ensure_scheduled_work_thread, is_reserved_scheduled_id,
    scheduled_work_thread_id,
};
pub use store::ThreadStore;
pub use tool_calls::ToolCallRecord;
pub(crate) use tool_calls::{
    MAX_TOOL_CALLS, attach_tool_calls, bounded_tool_calls, valid_tool_call_id,
};
pub(crate) use validation::generate_id;
pub use validation::{
    canonical_project_thread_id, validate_finish_reason, validate_id, validate_model,
    validate_output_kind, validate_project_id, validate_role,
};
pub use wake::{
    RunMessageIndex, WakeDeliveryState, WakeLane, WakeQueueItem, compact_settled_delegate_preview,
    group_messages_by_run_id, message_run_id, reopen_unread_steered_wakes, sort_wake_queue,
};

// Re-exports used internally by `restart.rs` (via `use super::*;`) and test submodules.
use crate::storage::{atomic, read};
use chrono::{DateTime, Utc};
#[cfg(test)]
use model::ThreadPreferences;
use serde::Deserialize;
#[cfg(test)]
use serde::Serialize;
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::path::PathBuf;
use std::{fs, io, path::Path};
use validation::parse_strict_record;
