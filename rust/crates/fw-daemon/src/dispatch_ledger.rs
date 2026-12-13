//! Native Dispatch Ledger persistence, Definition-of-Done (DoD) profiles, and
//! bearer-authenticated `/v1/dispatch/ledger` loopback HTTP route.
//!
//! Ports `usage-ledger/scripts/dispatch_ledger.py` and `usage-ledger/scripts/dod_profiles.py`
//! into `fw-daemon`:
//! - Strict schema validation (`schema == 1`, `deny_unknown_fields`, bounded lengths,
//!   validated IDs/owners/repos/SHAs/PRs/thread IDs/DoD profiles).
//! - Atomic writes via [`crate::storage::atomic`] and interoperable `.oslock` sidecar
//!   locking via [`crate::storage::lock`].
//! - Fail-closed symlink and Windows reparse-point checks on directory and leaf files.
//! - Secret redaction via [`crate::harness_api::redact_text`] on free-text fields.
//! - Deterministic bounded Markdown rendering (`render_markdown`).
#![forbid(unsafe_code)]

mod model;
mod profiles;
mod render;
mod route;
mod store;
mod validation;

pub use model::{
    CloseDispatchRequest, DispatchLedgerDocument, DispatchLedgerError, DispatchRow, DispatchState,
    DodProfile, PruneDispatchRequest, UpsertDispatchRequest,
};
pub use profiles::{default_dod_profiles, format_dod_markdown, resolve_dod_profiles};
pub use render::{list_rows, render_markdown, render_row_line};
pub(crate) use route::respond_dispatch_ledger;
pub use store::DispatchLedgerStore;
pub use validation::{
    normalize_head_sha, validate_dispatch_id, validate_dispatch_profile_ref,
    validate_dod_profile_name, validate_owner, validate_repo, validate_thread_id,
};

/// Loopback HTTP route path for reading and mutating the dispatch ledger.
pub const DISPATCH_LEDGER_PATH: &str = "/v1/dispatch/ledger";
/// Allowed HTTP methods on [`DISPATCH_LEDGER_PATH`].
pub const DISPATCH_LEDGER_ALLOW: &str = "GET, HEAD, POST, PATCH";
/// Persisted ledger JSON schema version (matches `dispatch_ledger.py` `SCHEMA = 1`).
pub const DISPATCH_LEDGER_SCHEMA: u8 = 1;
/// Default ledger filename inside `<daemon_dir>`.
pub const DISPATCH_LEDGER_FILE_NAME: &str = "dispatch-ledger.json";
/// OS lock sidecar suffix shared with `dispatch_ledger.py`.
pub const DISPATCH_LEDGER_LOCK_SUFFIX: &str = ".oslock";
/// Upper bound on `POST` / `PATCH /v1/dispatch/ledger` request bodies (32 KiB).
pub const MAX_DISPATCH_LEDGER_BODY_BYTES: usize = 32 * 1024;
/// Upper bound on persisted `dispatch-ledger.json` file size (4 MiB).
pub const MAX_DISPATCH_LEDGER_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum JSON nesting depth accepted for ledger files and request bodies.
pub const MAX_JSON_DEPTH: usize = 32;
/// Maximum number of active rows allowed in the ledger.
pub const MAX_ACTIVE_ROWS: usize = 200;
/// Maximum number of closed rows retained on write.
pub const MAX_CLOSED_ROWS: usize = 500;
/// Default number of closed rows retained by `prune`.
pub const KEEP_CLOSED_DEFAULT: usize = 50;
/// Default UTF-8 byte budget for `render_markdown`.
pub const RENDER_BYTES_DEFAULT: usize = 8 * 1024;
/// Minimum UTF-8 byte budget for `render_markdown`.
pub const RENDER_BYTES_MIN: usize = 256;
/// Maximum UTF-8 byte budget for `render_markdown`.
pub const RENDER_BYTES_MAX: usize = 256 * 1024;
/// Maximum length of a dispatch row `id` in characters.
pub const MAX_ID_CHARS: usize = 64;
/// Maximum length of a dispatch row `owner` in characters.
pub const MAX_OWNER_CHARS: usize = 32;
/// Maximum length of a dispatch row `task` in characters.
pub const MAX_TASK_CHARS: usize = 200;
/// Maximum length of a dispatch row `next_check` in characters.
pub const MAX_NEXT_CHECK_CHARS: usize = 200;
/// Maximum length of a dispatch row `thread_id` in characters.
pub const MAX_THREAD_ID_CHARS: usize = 128;
/// Maximum length of each segment in `repo` (`owner` or `name`).
pub const MAX_REPO_SEGMENT_CHARS: usize = 100;
/// Minimum hex length of `head_sha`.
pub const MIN_HEAD_SHA_CHARS: usize = 7;
/// Maximum hex length of `head_sha`.
pub const MAX_HEAD_SHA_CHARS: usize = 64;
/// Characters of `head_sha` shown in rendered Markdown lines.
pub const SHORT_SHA_CHARS: usize = 7;
/// Maximum length of a `dod_profile` name in characters.
pub const MAX_PROFILE_NAME_CHARS: usize = 64;
/// Maximum accepted pull request number (`10^9`).
pub const MAX_PR_NUMBER: u64 = 1_000_000_000;
/// Maximum number of DoD profiles resolved from a config object.
pub const MAX_DOD_PROFILES: usize = 64;
/// Maximum number of checklist items in a single DoD profile.
pub const MAX_DOD_ITEMS_PER_PROFILE: usize = 32;
/// Maximum characters in a single DoD checklist item.
pub const MAX_DOD_ITEM_CHARS: usize = 512;

/// Suffix for bound gate receipt sidecars.
const GATE_SIDECAR_SUFFIX: &str = ".gate.json";

#[cfg(test)]
mod tests;
