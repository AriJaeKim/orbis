//! Coach Loop lessons API (`GET`/`HEAD /v1/coach/lessons`,
//! `POST /v1/coach/lessons/propose`, `POST /v1/coach/lessons/verify`).
//!
//! Replaces the legacy Python Coach lessons surface inside `fw-daemon` with zero
//! new dependencies:
//! - `GET`/`HEAD` is strictly read-only: never creates, migrates, or mutates Coach stores.
//! - Runtime SQLite writes belong to the pinned Coach writer. HTTP proposals
//!   cannot shadow that ledger. Standalone JSON proposals use bearer auth,
//!   optional `expected_seq` CAS, a sibling lock and atomic rename.
//! - `POST /v1/coach/lessons/verify` fails closed over loopback HTTP (`403
//!   pinned_verifier_required`) because the shared bearer token has no per-seat
//!   caller-bound principal; verification requires a pinned MCP server identity.
//! - Fail-closed path & reparse verification via [`crate::storage`].
//! - Bounded output (`MAX_LESSONS`, `MAX_CLAIM_CHARS`, `MAX_NOTE_CHARS`) with
//!   secret redaction via [`crate::harness_api::redact_text`].
//! - Missing stores report `available: false` with `null` counts (never fake `0`s);
//!   corrupt, oversized, or redirected stores fail closed (`503` over HTTP).
#![forbid(unsafe_code)]

mod parse;
mod replay;
mod snapshot;
mod store;
mod validation;
mod writes;

pub(crate) use validation::{sanitize_single_line, valid_lesson_path};
pub(crate) use replay::snapshot_from_event_values;
pub use snapshot::{
    CoachLessonView, CoachLessonsSnapshot, LessonStateFilter, load_snapshot_for_dirs,
    load_snapshot_from_path, parse_query,
};
pub(crate) use snapshot::{load_canonical_snapshot, respond};
pub use writes::{
    CoachWriteError, ProposeLessonRequest, ProposeLessonResponse, VerifyLessonRequest,
    VerifyLessonResponse, propose_lesson_in_path, verify_lesson_in_path,
};
pub(crate) use writes::{respond_propose, respond_verify};

/// Loopback HTTP route path for Coach Loop lessons projection.
pub const COACH_LESSONS_PATH: &str = "/v1/coach/lessons";
/// Loopback HTTP route path for proposing a new Coach Loop lesson.
pub const COACH_LESSONS_PROPOSE_PATH: &str = "/v1/coach/lessons/propose";
/// Loopback HTTP route path for verifying a proposed Coach Loop lesson.
pub const COACH_LESSONS_VERIFY_PATH: &str = "/v1/coach/lessons/verify";
/// Maximum request body size accepted by Coach lesson write routes (32 KiB).
pub const MAX_COACH_WRITE_BODY_BYTES: usize = 32 * 1024;
/// Maximum number of lessons returned in `lessons` or `pending_l2`.
pub const MAX_LESSONS: usize = 200;
/// Maximum number of lessons stored on disk via write endpoints.
pub const MAX_STORED_LESSONS: usize = 10_000;
/// Maximum number of audit log entries retained in the Coach lessons JSON store.
pub const MAX_AUDIT_LOG_ENTRIES: usize = 256;
/// Maximum Unicode scalar values retained in [`CoachLessonView::claim`].
pub const MAX_CLAIM_CHARS: usize = 512;
/// Maximum Unicode scalar values retained in [`CoachLessonView::note`].
pub const MAX_NOTE_CHARS: usize = 384;
/// Maximum Unicode scalar values retained in [`CoachLessonView::title`].
pub const MAX_TITLE_CHARS: usize = 160;
/// Maximum Unicode scalar values retained in derived titles when `title` is omitted.
const DEFAULT_DERIVED_TITLE_CHARS: usize = 80;
/// Maximum Unicode scalar values retained in [`CoachLessonView::category`].
pub const MAX_CATEGORY_CHARS: usize = 64;
/// Maximum Unicode scalar values retained in [`CoachLessonView::tier`].
pub const MAX_TIER_CHARS: usize = 16;
/// Maximum Unicode scalar values accepted for proposer/verifier actor identifiers.
pub const MAX_ACTOR_CHARS: usize = 64;
/// Maximum Unicode scalar values accepted for a lesson operation name.
pub const MAX_OP_CHARS: usize = 64;
/// Maximum number of target node IDs retained per lesson.
pub const MAX_NODES: usize = 32;
/// Maximum Unicode scalar values retained per target node ID.
pub const MAX_NODE_CHARS: usize = 128;
/// Maximum Unicode scalar values accepted in a lesson ID.
const MAX_ID_CHARS: usize = 64;
/// Maximum on-disk byte size read for a Coach lessons snapshot/event file (4 MiB).
pub const MAX_STORE_BYTES: usize = 4 * 1024 * 1024;

const DEFAULT_SNAPSHOT_FILES: [&str; 2] = ["coach-lessons.json", "coach-lessons.jsonl"];
const DEFAULT_SQLITE_SUBDIR: &str = "lessons";
const DEFAULT_SQLITE_STORE_FILE: &str = "lessons.sqlite3";
const DEFAULT_WRITE_STORE_FILE: &str = "coach-lessons.json";
const DEFAULT_JSONL_STORE_FILE: &str = "coach-lessons.jsonl";
const MAX_COACH_SQLITE_EVENTS: usize = 10_000;
const STORE_LOCK_FILE: &str = ".coach-lessons.lock";
/// Maximum total time spent waiting for the Coach lessons store lock before failing closed.
pub const COACH_LOCK_WAIT_MS: u64 = 2_000;
/// Polling interval between lock acquisition attempts for the Coach lessons store.
pub const COACH_LOCK_POLL_MS: u64 = 15;
const DEFAULT_LESSON_OP: &str = "annotate";
const VALID_ADDITIVE_OPS: [&str; 2] = ["annotate", "add_check_step"];
const VALID_STATES: [&str; 8] = [
    "proposed",
    "verified",
    "active",
    "l2_pending",
    "approved",
    "rejected",
    "retired",
    "rolled_back",
];

#[cfg(test)]
mod tests;
