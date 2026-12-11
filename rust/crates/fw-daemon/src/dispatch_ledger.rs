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

use crate::{
    harness_api::redact_text,
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    storage::{
        atomic, ensure_dir_no_reparse, lock, read, regular_exists_no_follow, verify_dir_no_reparse,
        verify_parent_no_reparse,
    },
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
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
/// Number of non-blocking OS lock retries before reporting store busy.
const LOCK_RETRY_ATTEMPTS: usize = 20;
/// Sleep interval between OS lock retries, in milliseconds.
const LOCK_RETRY_DELAY_MS: u64 = 10;
/// Maximum `config.json` size read from `skill_dir` (1 MiB).
const MAX_CONFIG_FILE_BYTES: usize = 1024 * 1024;
/// Maximum `gates/queue.json` size read during evidence-gated close verification (8 MiB).
const MAX_GATE_QUEUE_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum receipt file size read during close verification (16 MiB, matches `gate_receipt.py`).
const MAX_RECEIPT_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum `.gate.json` sidecar size read during close verification (64 KiB, matches `gate_receipt.py`).
const MAX_SIDECAR_FILE_BYTES: usize = 64 * 1024;
/// Expected schema version for bound `.gate.json` sidecars.
const GATE_SIDECAR_SCHEMA_VERSION: u64 = 1;
/// Required full Git SHA-1 length for evidence-gated PR closes.
const FULL_GIT_SHA1_CHARS: usize = 40;
/// Full Git SHA-256 length accepted in receipt and sidecar commit fields.
const FULL_GIT_SHA256_CHARS: usize = 64;
/// Minimum abbreviated SHA prefix length accepted in queue entry expectations.
const MIN_GATE_SHA_PREFIX_CHARS: usize = 7;
/// Suffix for bound gate receipt sidecars.
const GATE_SIDECAR_SUFFIX: &str = ".gate.json";
/// Required verifier suite for PR / `fw_pr` evidence-gated closes.
const CLOSE_GATE_REQUIRED_SUITE: &str = "core";
/// Recognized Fleet Watch verifier suites (matches `gate_receipt.SUITES`).
const VALID_GATE_SUITES: [&str; 3] = ["core", "gui", "integration"];
/// Full CORE verifier lane name (matches `gate_receipt.FULL_CORE`).
const FULL_CORE_LANE: &str = "full_core";
/// Recognized fast CORE verifier lane names (matches `gate_receipt.FAST_CORE_COMMANDS`).
const FAST_CORE_LANES: [&str; 3] = ["fast_desktop", "fast_rust", "fast_docs"];

/// Built-in default DoD profile checklists (parity with `usage-ledger/scripts/dod_profiles.py`).
const DEFAULT_DOD_FW_PR: [&str; 6] = [
    "Open a draft PR from your own worktree.",
    "Include Human and AI sections and a standalone, non-empty `Callers checked:` line.",
    "Verify Hosted Smoke PASS at the exact PR head.",
    "Get two independent blind reviews at that exact head.",
    "Get a bound CORE `gate_queue` PASS receipt for that exact head.",
    "Follow the repository's merge procedure after the reviews and receipt are in.",
];

const DEFAULT_DOD_FW_INSTALL: [&str; 7] = [
    "Verify a clean default branch and a clean, detached installation checkout at the intended revision.",
    "Record the rollback revision and hash the pre-install backup, including the active task XML and excluding `daemon.lock`.",
    "Run the headless installer with `--with-collab`.",
    "Verify `--check --json` exits 0.",
    "Verify installed `collab_mcp` file parity and a successful import.",
    "Verify the running `pythonw` process has window handle 0.",
    "Verify `workflow_audit` exits 0.",
];

const DEFAULT_DOD_BLIND_REVIEW: [&str; 3] = [
    "Inspect the diff blind at the exact head before reading prior reviews.",
    "Run targeted local tests and record the results.",
    "Post ACCEPT or REVISE at that head, with severity and `file:line` for each finding.",
];

const DEFAULT_DOD_RESEARCH_SPEC: [&str; 2] = [
    "Investigate read-only, without edits or a PR.",
    "Post concise findings or a spec to the collaboration channel and tag the designated reviewer.",
];

/// Lifecycle state of a dispatch row (render/list order: most urgent first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchState {
    InFlight,
    AwaitingReview,
    AwaitingCore,
    Blocked,
    Done,
    Cancelled,
}

impl DispatchState {
    /// Returns `true` for states representing work still in flight.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::InFlight | Self::AwaitingReview | Self::AwaitingCore | Self::Blocked
        )
    }

    /// Returns `true` for terminal states (`done`, `cancelled`).
    #[must_use]
    pub const fn is_closed(self) -> bool {
        !self.is_active()
    }

    /// Deterministic sort rank matching `dispatch_ledger.py` `STATE_ORDER`.
    #[must_use]
    pub const fn sort_rank(self) -> u8 {
        match self {
            Self::InFlight => 0,
            Self::AwaitingReview => 1,
            Self::AwaitingCore => 2,
            Self::Blocked => 3,
            Self::Done => 4,
            Self::Cancelled => 5,
        }
    }

    /// Canonical snake_case string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InFlight => "in_flight",
            Self::AwaitingReview => "awaiting_review",
            Self::AwaitingCore => "awaiting_core",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A single durable dispatch ledger row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchRow {
    pub id: String,
    pub owner: String,
    pub task: String,
    pub repo: Option<String>,
    pub pr: Option<u64>,
    pub head_sha: Option<String>,
    pub state: DispatchState,
    pub next_check: Option<String>,
    pub thread_id: Option<String>,
    pub dod_profile: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// On-disk JSON document for `dispatch-ledger.json` (schema v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchLedgerDocument {
    pub schema: u8,
    pub updated_at: Option<String>,
    pub rows: BTreeMap<String, DispatchRow>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub evidence_gated_close: bool,
}

impl Default for DispatchLedgerDocument {
    fn default() -> Self {
        Self {
            schema: DISPATCH_LEDGER_SCHEMA,
            updated_at: None,
            rows: BTreeMap::new(),
            evidence_gated_close: false,
        }
    }
}

/// Resolved Definition-of-Done profile checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DodProfile {
    pub checklist: Vec<String>,
}

/// Error returned by dispatch ledger validation, DoD resolution, or storage I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchLedgerError {
    InvalidInput(&'static str),
    NotFound,
    ActiveLimitReached,
    StoreUnavailable,
}

impl fmt::Display for DispatchLedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid dispatch ledger input: {code}"),
            Self::NotFound => write!(f, "dispatch ledger row not found"),
            Self::ActiveLimitReached => write!(f, "dispatch ledger active row limit reached"),
            Self::StoreUnavailable => write!(f, "dispatch ledger store unavailable"),
        }
    }
}

impl std::error::Error for DispatchLedgerError {}

// ---- Validation helpers ---------------------------------------------------------------------

fn has_control_char(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7F)
}

/// Validate a dispatch row `id`: `[A-Za-z0-9][A-Za-z0-9._:-]{0,63}`.
#[must_use]
pub fn validate_dispatch_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=MAX_ID_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Validate a dispatch row `owner`: `[A-Za-z0-9][A-Za-z0-9._-]{0,31}`.
#[must_use]
pub fn validate_owner(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=MAX_OWNER_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validate a `repo` slug: `[A-Za-z0-9][A-Za-z0-9._-]{0,99}(/[A-Za-z0-9._-]{1,100})?`.
#[must_use]
pub fn validate_repo(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let mut parts = value.split('/');
    let Some(first) = parts.next() else {
        return false;
    };
    let second = parts.next();
    if parts.next().is_some() {
        return false;
    }
    let fb = first.as_bytes();
    if !(1..=MAX_REPO_SEGMENT_CHARS).contains(&fb.len())
        || !fb[0].is_ascii_alphanumeric()
        || !fb[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    if let Some(seg) = second {
        let sb = seg.as_bytes();
        if !(1..=MAX_REPO_SEGMENT_CHARS).contains(&sb.len())
            || !sb
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return false;
        }
    }
    true
}

/// Validate and normalize a git commit `head_sha` (`[0-9a-f]{7,64}`, lowercased).
pub fn normalize_head_sha(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    if (MIN_HEAD_SHA_CHARS..=MAX_HEAD_SHA_CHARS).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        Some(lower)
    } else {
        None
    }
}

/// Validate a `thread_id`: `[A-Za-z0-9][A-Za-z0-9._:/-]*`, trimmed, <= 128 chars.
#[must_use]
pub fn validate_thread_id(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_THREAD_ID_CHARS || has_control_char(trimmed) {
        return false;
    }
    let bytes = trimmed.as_bytes();
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
}

/// Validate a dispatch row `dod_profile` reference: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`.
#[must_use]
pub fn validate_dispatch_profile_ref(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=MAX_PROFILE_NAME_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validate a DoD profile definition name (`dod_profiles.py`): `[a-z][a-z0-9_-]*`.
#[must_use]
pub fn validate_dod_profile_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=MAX_PROFILE_NAME_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn validate_pr(pr: u64) -> bool {
    (1..=MAX_PR_NUMBER).contains(&pr)
}

fn validate_timestamp(value: &str) -> bool {
    !value.is_empty()
        && !has_control_char(value)
        && DateTime::parse_from_rfc3339(value).is_ok()
}

fn format_utc_iso(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn clean_and_redact_text(
    raw: &str,
    max_chars: usize,
    allow_empty: bool,
    err_code: &'static str,
) -> Result<Option<String>, DispatchLedgerError> {
    let trimmed = raw.trim();
    if has_control_char(trimmed) {
        return Err(DispatchLedgerError::InvalidInput(err_code));
    }
    if trimmed.is_empty() {
        return if allow_empty {
            Ok(None)
        } else {
            Err(DispatchLedgerError::InvalidInput(err_code))
        };
    }
    if trimmed.chars().count() > max_chars {
        return Err(DispatchLedgerError::InvalidInput(err_code));
    }
    let redacted = redact_text(trimmed);
    let clean = redacted.trim();
    if clean.chars().count() <= max_chars {
        Ok(Some(clean.to_owned()))
    } else {
        Ok(Some(clean.chars().take(max_chars).collect()))
    }
}

fn validate_row(key: &str, row: &DispatchRow) -> Result<DispatchRow, DispatchLedgerError> {
    if row.id != key || !validate_dispatch_id(&row.id) {
        return Err(DispatchLedgerError::InvalidInput("invalid_id"));
    }
    if !validate_owner(&row.owner) {
        return Err(DispatchLedgerError::InvalidInput("invalid_owner"));
    }
    let task = clean_and_redact_text(&row.task, MAX_TASK_CHARS, false, "invalid_task")?
        .ok_or(DispatchLedgerError::InvalidInput("invalid_task"))?;
    let repo = match row.repo.as_deref() {
        None | Some("") => None,
        Some(r) if validate_repo(r) => Some(r.to_owned()),
        Some(_) => return Err(DispatchLedgerError::InvalidInput("invalid_repo")),
    };
    let pr = match row.pr {
        None => None,
        Some(n) if validate_pr(n) => Some(n),
        Some(_) => return Err(DispatchLedgerError::InvalidInput("invalid_pr")),
    };
    let head_sha = match row.head_sha.as_deref() {
        None | Some("") => None,
        Some(sha) => Some(
            normalize_head_sha(sha)
                .ok_or(DispatchLedgerError::InvalidInput("invalid_head_sha"))?,
        ),
    };
    let next_check = match row.next_check.as_deref() {
        None | Some("") => None,
        Some(s) => clean_and_redact_text(s, MAX_NEXT_CHECK_CHARS, true, "invalid_next_check")?,
    };
    let thread_id = match row.thread_id.as_deref() {
        None | Some("") => None,
        Some(t) if validate_thread_id(t) => Some(t.trim().to_owned()),
        Some(_) => return Err(DispatchLedgerError::InvalidInput("invalid_thread_id")),
    };
    let dod_profile = match row.dod_profile.as_deref() {
        None | Some("") => None,
        Some(p) if validate_dispatch_profile_ref(p) => Some(p.to_owned()),
        Some(_) => return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile")),
    };
    if !validate_timestamp(&row.created_at) || !validate_timestamp(&row.updated_at) {
        return Err(DispatchLedgerError::InvalidInput("invalid_timestamp"));
    }
    Ok(DispatchRow {
        id: row.id.clone(),
        owner: row.owner.clone(),
        task,
        repo,
        pr,
        head_sha,
        state: row.state,
        next_check,
        thread_id,
        dod_profile,
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
    })
}

// ---- DoD Profiles ---------------------------------------------------------------------------

/// Return the built-in default Fleet Watch DoD profiles.
#[must_use]
pub fn default_dod_profiles() -> BTreeMap<String, DodProfile> {
    let mut map = BTreeMap::new();
    map.insert(
        "fw_pr".to_owned(),
        DodProfile {
            checklist: DEFAULT_DOD_FW_PR.iter().map(|s| (*s).to_owned()).collect(),
        },
    );
    map.insert(
        "fw_install".to_owned(),
        DodProfile {
            checklist: DEFAULT_DOD_FW_INSTALL
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        },
    );
    map.insert(
        "blind_review".to_owned(),
        DodProfile {
            checklist: DEFAULT_DOD_BLIND_REVIEW
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        },
    );
    map.insert(
        "research_spec".to_owned(),
        DodProfile {
            checklist: DEFAULT_DOD_RESEARCH_SPEC
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        },
    );
    map
}

/// Resolve and strictly validate `dod_profiles` from a decoded Fleet Watch config JSON value.
pub fn resolve_dod_profiles(
    config: &Value,
) -> Result<BTreeMap<String, DodProfile>, DispatchLedgerError> {
    let Some(obj) = config.as_object() else {
        return Err(DispatchLedgerError::InvalidInput("invalid_dod_config"));
    };
    let mut profiles = default_dod_profiles();
    let Some(raw_overrides) = obj.get("dod_profiles") else {
        return Ok(profiles);
    };
    let Some(overrides) = raw_overrides.as_object() else {
        return Err(DispatchLedgerError::InvalidInput("invalid_dod_profiles"));
    };
    if overrides.len() > MAX_DOD_PROFILES {
        return Err(DispatchLedgerError::InvalidInput("too_many_dod_profiles"));
    }
    for (name, profile_val) in overrides {
        if !validate_dod_profile_name(name) {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile_name"));
        }
        let Some(profile_obj) = profile_val.as_object() else {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile"));
        };
        if profile_obj.len() != 1 || !profile_obj.contains_key("checklist") {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile"));
        }
        let Some(items_val) = profile_obj.get("checklist").and_then(Value::as_array) else {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_checklist"));
        };
        if items_val.is_empty() || items_val.len() > MAX_DOD_ITEMS_PER_PROFILE {
            return Err(DispatchLedgerError::InvalidInput("invalid_dod_checklist"));
        }
        let mut checklist = Vec::with_capacity(items_val.len());
        for item_val in items_val {
            let Some(item_str) = item_val.as_str() else {
                return Err(DispatchLedgerError::InvalidInput("invalid_dod_item"));
            };
            if item_str.contains('\n')
                || item_str.contains('\r')
                || has_control_char(item_str)
            {
                return Err(DispatchLedgerError::InvalidInput("invalid_dod_item"));
            }
            let trimmed = item_str.trim();
            if trimmed.is_empty() || trimmed.chars().count() > MAX_DOD_ITEM_CHARS {
                return Err(DispatchLedgerError::InvalidInput("invalid_dod_item"));
            }
            checklist.push(redact_text(trimmed));
        }
        profiles.insert(name.clone(), DodProfile { checklist });
    }
    Ok(profiles)
}

/// Format a resolved DoD profile as a pasteable Markdown checklist block.
#[must_use]
pub fn format_dod_markdown(name: &str, profile: &DodProfile) -> String {
    let mut lines = Vec::with_capacity(profile.checklist.len() + 2);
    lines.push(format!("**Definition of done (`{name}`)**"));
    lines.push(String::new());
    for item in &profile.checklist {
        lines.push(format!("- [ ] {item}"));
    }
    lines.join("\n")
}

// ---- Request Payloads -----------------------------------------------------------------------

fn deserialize_double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

/// Request payload for creating or updating a dispatch row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertDispatchRequest {
    pub id: String,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub state: Option<DispatchState>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub next_check: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub repo: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub pr: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub head_sha: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub thread_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub dod_profile: Option<Option<String>>,
}

/// Request payload for closing a dispatch row (`done` or `cancelled`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseDispatchRequest {
    pub id: String,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub next_check: Option<Option<String>>,
    #[serde(default)]
    pub gate_entry: Option<u64>,
}

/// Request payload for pruning closed dispatch rows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PruneDispatchRequest {
    #[serde(default)]
    pub keep_closed: Option<usize>,
}

/// Unified `POST /v1/dispatch/ledger` action envelope.
///
/// When `action` is omitted, defaults to `"upsert"`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct PostLedgerPayload {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    state: Option<DispatchState>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    next_check: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    repo: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pr: Option<Option<u64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    head_sha: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    thread_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    dod_profile: Option<Option<String>>,
    #[serde(default)]
    cancelled: Option<bool>,
    #[serde(default)]
    keep_closed: Option<usize>,
    #[serde(default)]
    gate_entry: Option<u64>,
}

// ---- Rendering ------------------------------------------------------------------------------

/// Render one deterministic Markdown line for a dispatch row.
#[must_use]
pub fn render_row_line(row: &DispatchRow) -> String {
    let mut parts = vec![format!(
        "- `{}` **{}** {}: {}",
        row.id,
        row.state.as_str(),
        row.owner,
        row.task
    )];
    let mut where_parts = Vec::new();
    if let Some(ref repo) = row.repo {
        where_parts.push(repo.clone());
    }
    if let Some(pr) = row.pr {
        where_parts.push(format!("#{pr}"));
    }
    if let Some(ref sha) = row.head_sha {
        let short: String = sha.chars().take(SHORT_SHA_CHARS).collect();
        where_parts.push(format!("@{short}"));
    }
    if !where_parts.is_empty() {
        parts.push(where_parts.join(" "));
    }
    if let Some(ref next_check) = row.next_check {
        parts.push(format!("next: {next_check}"));
    }
    if let Some(ref dod_profile) = row.dod_profile {
        parts.push(format!("dod: {dod_profile}"));
    }
    if let Some(ref thread_id) = row.thread_id {
        parts.push(format!("thread: {thread_id}"));
    }
    parts.join(" · ")
}

fn fit_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Return rows ordered by urgency (`state.sort_rank()`) then `id`.
#[must_use]
pub fn list_rows(
    doc: &DispatchLedgerDocument,
    active_only: bool,
    owner: Option<&str>,
) -> Vec<DispatchRow> {
    let mut out: Vec<DispatchRow> = doc
        .rows
        .values()
        .filter(|r| (!active_only || r.state.is_active()) && owner.is_none_or(|o| r.owner == o))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.state
            .sort_rank()
            .cmp(&b.state.sort_rank())
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// Render the compact deterministic Markdown summary of active rows, bounded to `max_bytes`.
pub fn render_markdown(
    doc: &DispatchLedgerDocument,
    max_bytes: Option<usize>,
) -> Result<String, DispatchLedgerError> {
    let limit = max_bytes.unwrap_or(RENDER_BYTES_DEFAULT);
    if !(RENDER_BYTES_MIN..=RENDER_BYTES_MAX).contains(&limit) {
        return Err(DispatchLedgerError::InvalidInput("invalid_max_bytes"));
    }
    let active = list_rows(doc, true, None);
    let closed = doc.rows.len().saturating_sub(active.len());
    let updated = doc.updated_at.as_deref().unwrap_or("never");
    let mut text = format!(
        "# Dispatch ledger\n\nupdated {updated} · {} active · {closed} closed\n\n",
        active.len()
    );
    if active.is_empty() {
        text.push_str("Nothing in flight.\n");
        return Ok(fit_utf8(&text, limit));
    }
    for (idx, row) in active.iter().enumerate() {
        let mut line = render_row_line(row);
        line.push('\n');
        let remaining_after = active.len().saturating_sub(idx + 1);
        let tail = format!(
            "- … {} more active row(s) not shown (see the ledger JSON)\n",
            remaining_after + 1
        );
        let reserve = if remaining_after > 0 { tail.len() } else { 0 };
        if text.len() + line.len() + reserve > limit {
            text.push_str(&tail);
            return Ok(fit_utf8(&text, limit));
        }
        text.push_str(&line);
    }
    Ok(fit_utf8(&text, limit))
}

// ---- Persistent Store -----------------------------------------------------------------------

/// Durable, thread-safe, no-reparse store for `dispatch-ledger.json`.
#[derive(Clone, Debug)]
pub struct DispatchLedgerStore {
    path: PathBuf,
    skill_dir: Option<PathBuf>,
    guard: Arc<Mutex<()>>,
}

impl DispatchLedgerStore {
    /// Create a store rooted at `<state_dir>/dispatch-ledger.json`.
    #[must_use]
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join(DISPATCH_LEDGER_FILE_NAME),
            skill_dir: None,
            guard: Arc::new(Mutex::new(())),
        }
    }

    /// Create a store backed by an explicit ledger file path.
    #[must_use]
    pub fn from_path(path: PathBuf) -> Self {
        Self {
            path,
            skill_dir: None,
            guard: Arc::new(Mutex::new(())),
        }
    }

    /// Attach the Fleet Watch skill directory containing `config.json`.
    #[must_use]
    pub fn with_skill_dir(mut self, skill_dir: PathBuf) -> Self {
        self.skill_dir = Some(skill_dir);
        self
    }

    /// Backing JSON file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Configured Fleet Watch skill directory, if any.
    #[must_use]
    pub fn skill_dir(&self) -> Option<&Path> {
        self.skill_dir.as_deref()
    }

    fn read_skill_config(
        &self,
        override_skill_dir: Option<&Path>,
    ) -> Result<Option<Value>, DispatchLedgerError> {
        let Some(dir) = override_skill_dir.or(self.skill_dir.as_deref()) else {
            return Ok(None);
        };
        if dir.as_os_str().is_empty() {
            return Ok(None);
        }
        verify_dir_no_reparse(dir).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let config_path = dir.join("config.json");
        let exists = regular_exists_no_follow(&config_path)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        if !exists {
            return Ok(None);
        }
        let raw = read(&config_path, MAX_CONFIG_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let value = parse_strict(
            strip_utf8_bom(&raw),
            Limits {
                max_bytes: MAX_CONFIG_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::InvalidInput("invalid_dod_config"))?;
        Ok(Some(value))
    }

    /// Load resolved DoD profiles from `<skill_dir>/config.json`, falling back to defaults when absent.
    pub fn load_dod_profiles(
        &self,
        override_skill_dir: Option<&Path>,
    ) -> Result<BTreeMap<String, DodProfile>, DispatchLedgerError> {
        match self.read_skill_config(override_skill_dir)? {
            Some(config) => resolve_dod_profiles(&config),
            None => Ok(default_dod_profiles()),
        }
    }

    fn evidence_gated_close_active(
        &self,
        doc: &mut DispatchLedgerDocument,
        mark_if_configured: bool,
    ) -> Result<bool, DispatchLedgerError> {
        if let Some(config) = self.read_skill_config(None)? {
            let Some(obj) = config.as_object() else {
                return Err(DispatchLedgerError::InvalidInput("invalid_dod_config"));
            };
            if let Some(raw_flag) = obj.get("evidence_gated_close") {
                let Some(enabled) = raw_flag.as_bool() else {
                    return Err(DispatchLedgerError::InvalidInput(
                        "invalid_evidence_gated_close",
                    ));
                };
                if enabled {
                    if mark_if_configured {
                        doc.evidence_gated_close = true;
                    }
                    return Ok(true);
                }
            }
        }
        Ok(doc.evidence_gated_close)
    }

    fn load_gate_queue_config(&self) -> Result<GateQueueConfig, DispatchLedgerError> {
        let Some(skill_dir) = self.skill_dir.as_deref().filter(|d| !d.as_os_str().is_empty())
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        };
        let Some(config) = self.read_skill_config(None)? else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        };
        let Some(rules) = config.get("workflow_rules").and_then(Value::as_object) else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        };
        let Some(slots_obj) = rules.get("slots").and_then(Value::as_object) else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        };
        if slots_obj.is_empty() {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        }
        let mut slots = BTreeMap::new();
        let mut seen_lower = std::collections::BTreeSet::new();
        for (slot_name, suite_val) in slots_obj {
            if !is_valid_gate_slot(slot_name) {
                return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
            }
            if !seen_lower.insert(slot_name.to_ascii_lowercase()) {
                return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
            }
            let Some(suite) = suite_val.as_str() else {
                return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
            };
            if !VALID_GATE_SUITES.contains(&suite) {
                return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
            }
            slots.insert(slot_name.clone(), suite.to_owned());
        }

        let Some(gq) = rules.get("gate_queue").and_then(Value::as_object) else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        };
        let Some(github_repo) = gq
            .get("github_repo")
            .and_then(Value::as_str)
            .and_then(canonical_github_repo)
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        };
        let Some(queue_file) = gq
            .get("queue_file")
            .and_then(Value::as_str)
            .filter(|s| is_safe_relative_subpath(s, false))
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        };
        let Some(receipt_subdir) = gq
            .get("receipt_subdir")
            .and_then(Value::as_str)
            .filter(|s| is_safe_relative_subpath(s, true))
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_config_invalid"));
        };

        let raw_state_root = match rules.get("state_dir") {
            Some(Value::String(own)) if is_safe_absolute_path(own) => PathBuf::from(own),
            Some(Value::Null) | None => {
                let Some(subdir) = rules
                    .get("state_subdir")
                    .and_then(Value::as_str)
                    .filter(|s| is_safe_relative_subpath(s, false))
                else {
                    return Err(DispatchLedgerError::InvalidInput(
                        "gate_queue_config_invalid",
                    ));
                };
                skill_dir.join("daemon").join(subdir)
            }
            Some(_) => {
                return Err(DispatchLedgerError::InvalidInput(
                    "gate_queue_config_invalid",
                ));
            }
        };

        verify_dir_no_reparse(&raw_state_root)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let state_root = std::fs::canonicalize(&raw_state_root)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;

        let raw_queue_path = raw_state_root.join(queue_file);
        verify_parent_no_reparse(&raw_queue_path)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let queue_exists = regular_exists_no_follow(&raw_queue_path)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        if !queue_exists {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_unavailable"));
        }
        let canonical_queue = std::fs::canonicalize(&raw_queue_path)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        if !canonical_queue.starts_with(&state_root) || canonical_queue == state_root {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_unavailable"));
        }

        let raw_receipts_root = raw_state_root.join(receipt_subdir);
        verify_dir_no_reparse(&raw_receipts_root)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let receipts_root = std::fs::canonicalize(&raw_receipts_root)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        if !receipts_root.starts_with(&state_root) {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_unavailable"));
        }

        Ok(GateQueueConfig {
            queue_path: raw_queue_path,
            receipts_root,
            github_repo: github_repo.to_owned(),
            slots,
        })
    }

    fn verify_gate_close_evidence(
        &self,
        row: &DispatchRow,
        gate_entry: Option<u64>,
    ) -> Result<(), DispatchLedgerError> {
        let Some(repo) = row.repo.as_deref().and_then(canonical_github_repo) else {
            return Err(DispatchLedgerError::InvalidInput(
                "evidence_gated_close_missing_identity",
            ));
        };
        let Some(pr) = row.pr else {
            return Err(DispatchLedgerError::InvalidInput(
                "evidence_gated_close_missing_identity",
            ));
        };
        let Some(head) = row
            .head_sha
            .as_deref()
            .filter(|h| h.len() == FULL_GIT_SHA1_CHARS && h.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            return Err(DispatchLedgerError::InvalidInput(
                "evidence_gated_close_missing_identity",
            ));
        };
        let Some(entry_id) = gate_entry.filter(|&id| id > 0) else {
            return Err(DispatchLedgerError::InvalidInput("missing_gate_entry"));
        };

        let cfg = self.load_gate_queue_config()?;

        // Ledger row repo must match configured workflow_rules.gate_queue.github_repo.
        if !repo.eq_ignore_ascii_case(&cfg.github_repo) {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"));
        }

        let queue_raw = read(&cfg.queue_path, MAX_GATE_QUEUE_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let queue_val = parse_strict(
            strip_utf8_bom(&queue_raw),
            Limits {
                max_bytes: MAX_GATE_QUEUE_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let Some(entries) = queue_val.get("entries").and_then(Value::as_array) else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_unavailable"));
        };

        let Some(entry) = entries.iter().find_map(|item| {
            let obj = item.as_object()?;
            (obj.get("id").and_then(Value::as_u64) == Some(entry_id)).then_some(obj)
        }) else {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_not_found"));
        };

        let entry_state = entry
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if entry_state != "passed" {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_not_passed"));
        }

        let entry_head = entry
            .get("head")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let entry_pr = entry.get("pr").and_then(Value::as_u64);
        let entry_repo = entry
            .get("repo")
            .and_then(Value::as_str)
            .and_then(canonical_github_repo);
        let entry_slot = entry
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mapped_suite = cfg.slots.get(entry_slot).map(String::as_str);

        if !entry_head.eq_ignore_ascii_case(head)
            || entry_pr != Some(pr)
            || entry_repo.is_none_or(|r| !r.eq_ignore_ascii_case(&cfg.github_repo))
            || mapped_suite != Some(CLOSE_GATE_REQUIRED_SUITE)
        {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"));
        }

        let bound_run = entry.get("bound_run").and_then(Value::as_bool) == Some(true);
        let sidecar_ver = entry.get("sidecar_schema_version").and_then(Value::as_u64);
        let Some(entry_base) = entry
            .get("base")
            .and_then(Value::as_str)
            .filter(|s| is_valid_sha_prefix(s))
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_unbound"));
        };
        let Some(entry_merge) = entry
            .get("merge")
            .and_then(Value::as_str)
            .filter(|s| is_valid_sha_prefix(s))
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_unbound"));
        };
        let Some(receipt_str) = entry
            .get("receipt")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_unbound"));
        };
        if !bound_run || sidecar_ver != Some(GATE_SIDECAR_SCHEMA_VERSION) {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_unbound"));
        }

        let (receipt_path, sidecar_path) =
            resolve_contained_receipt_paths(&cfg.receipts_root, receipt_str)?;

        let receipt_bytes = read(&receipt_path, MAX_RECEIPT_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
        let receipt_val = parse_strict(
            strip_utf8_bom(&receipt_bytes),
            Limits {
                max_bytes: MAX_RECEIPT_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;

        let receipt_head = validate_passed_receipt(&receipt_val, CLOSE_GATE_REQUIRED_SUITE)?;

        let sidecar_bytes = read(&sidecar_path, MAX_SIDECAR_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
        let sidecar_val = parse_strict(
            strip_utf8_bom(&sidecar_bytes),
            Limits {
                max_bytes: MAX_SIDECAR_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;

        let expected_digest = hex::encode(Sha256::digest(&receipt_bytes));
        validate_bound_sidecar(
            &sidecar_val,
            &receipt_val,
            &BoundReceiptExpectations {
                receipt_head: &receipt_head,
                expected_digest: &expected_digest,
                cfg: &cfg,
                pr,
                pr_head: head,
                entry_base,
                entry_merge,
                entry_slot,
                required_suite: CLOSE_GATE_REQUIRED_SUITE,
            },
        )
    }

    fn lock_path(&self) -> PathBuf {
        let mut os = self.path.as_os_str().to_os_string();
        os.push(DISPATCH_LEDGER_LOCK_SUFFIX);
        PathBuf::from(os)
    }

    fn acquire_os_lock(&self) -> Result<std::fs::File, DispatchLedgerError> {
        let lock_path = self.lock_path();
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_no_reparse(parent).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        }
        for attempt in 0..LOCK_RETRY_ATTEMPTS {
            match lock(&lock_path) {
                Ok(Some(file)) => return Ok(file),
                Ok(None) => {
                    if attempt + 1 == LOCK_RETRY_ATTEMPTS {
                        return Err(DispatchLedgerError::StoreUnavailable);
                    }
                    thread::sleep(Duration::from_millis(LOCK_RETRY_DELAY_MS));
                }
                Err(_) => return Err(DispatchLedgerError::StoreUnavailable),
            }
        }
        Err(DispatchLedgerError::StoreUnavailable)
    }

    fn load_unlocked(&self) -> Result<DispatchLedgerDocument, DispatchLedgerError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            verify_dir_no_reparse(parent).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        }
        let exists = regular_exists_no_follow(&self.path)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        if !exists {
            return Ok(DispatchLedgerDocument::default());
        }
        let raw = read(&self.path, MAX_DISPATCH_LEDGER_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let value = parse_strict(
            &raw,
            Limits {
                max_bytes: MAX_DISPATCH_LEDGER_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let doc: DispatchLedgerDocument =
            serde_json::from_value(value).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        if doc.schema != DISPATCH_LEDGER_SCHEMA {
            return Err(DispatchLedgerError::StoreUnavailable);
        }
        if let Some(ref ts) = doc.updated_at
            && !validate_timestamp(ts)
        {
            return Err(DispatchLedgerError::StoreUnavailable);
        }
        let mut clean_rows = BTreeMap::new();
        for (k, row) in &doc.rows {
            let checked =
                validate_row(k, row).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
            clean_rows.insert(k.clone(), checked);
        }
        Ok(DispatchLedgerDocument {
            schema: DISPATCH_LEDGER_SCHEMA,
            updated_at: doc.updated_at,
            rows: clean_rows,
            evidence_gated_close: doc.evidence_gated_close,
        })
    }

    fn save_unlocked(
        &self,
        doc: &mut DispatchLedgerDocument,
        stamp: &str,
    ) -> Result<(), DispatchLedgerError> {
        bound_closed_rows(doc);
        doc.schema = DISPATCH_LEDGER_SCHEMA;
        doc.updated_at = Some(stamp.to_owned());
        let mut bytes = serde_json::to_vec_pretty(doc)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_DISPATCH_LEDGER_FILE_BYTES {
            return Err(DispatchLedgerError::InvalidInput("ledger_too_large"));
        }
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_no_reparse(parent).map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        }
        let _ = regular_exists_no_follow(&self.path)
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        atomic(&self.path, &bytes, None).map_err(|_| DispatchLedgerError::StoreUnavailable)
    }

    /// Read and validate the current ledger document.
    pub fn load(&self) -> Result<DispatchLedgerDocument, DispatchLedgerError> {
        let _guard = self
            .guard
            .lock()
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        self.load_unlocked()
    }

    /// Create or update a single dispatch row atomically.
    pub fn upsert(
        &self,
        req: UpsertDispatchRequest,
        now: DateTime<Utc>,
    ) -> Result<DispatchRow, DispatchLedgerError> {
        if !validate_dispatch_id(&req.id) {
            return Err(DispatchLedgerError::InvalidInput("invalid_id"));
        }
        if let Some(ref owner) = req.owner
            && !validate_owner(owner)
        {
            return Err(DispatchLedgerError::InvalidInput("invalid_owner"));
        }
        let cleaned_task = match req.task.as_deref() {
            Some(t) => Some(
                clean_and_redact_text(t, MAX_TASK_CHARS, false, "invalid_task")?
                    .ok_or(DispatchLedgerError::InvalidInput("invalid_task"))?,
            ),
            None => None,
        };
        let cleaned_next_check = match req.next_check {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) => Some(clean_and_redact_text(
                s,
                MAX_NEXT_CHECK_CHARS,
                true,
                "invalid_next_check",
            )?),
        };
        let cleaned_repo = match req.repo {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) if s.is_empty() => Some(None),
            Some(Some(ref s)) if validate_repo(s) => Some(Some(s.clone())),
            Some(Some(_)) => return Err(DispatchLedgerError::InvalidInput("invalid_repo")),
        };
        let cleaned_pr = match req.pr {
            None => None,
            Some(None) => Some(None),
            Some(Some(n)) if validate_pr(n) => Some(Some(n)),
            Some(Some(_)) => return Err(DispatchLedgerError::InvalidInput("invalid_pr")),
        };
        let cleaned_sha = match req.head_sha {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) if s.is_empty() => Some(None),
            Some(Some(ref s)) => Some(Some(
                normalize_head_sha(s)
                    .ok_or(DispatchLedgerError::InvalidInput("invalid_head_sha"))?,
            )),
        };
        let cleaned_thread = match req.thread_id {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) if s.is_empty() => Some(None),
            Some(Some(ref s)) if validate_thread_id(s) => Some(Some(s.trim().to_owned())),
            Some(Some(_)) => return Err(DispatchLedgerError::InvalidInput("invalid_thread_id")),
        };
        let cleaned_profile = match req.dod_profile {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) if s.is_empty() => Some(None),
            Some(Some(ref s)) if validate_dispatch_profile_ref(s) => Some(Some(s.clone())),
            Some(Some(_)) => return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile")),
        };

        let _guard = self
            .guard
            .lock()
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let _os_lock = self.acquire_os_lock()?;
        let mut doc = self.load_unlocked()?;
        let stamp = format_utc_iso(now);

        let old = doc.rows.get(&req.id).cloned();
        let mut row = match old.as_ref() {
            Some(existing) => existing.clone(),
            None => {
                let owner = req
                    .owner
                    .clone()
                    .ok_or(DispatchLedgerError::InvalidInput("missing_owner"))?;
                let task = cleaned_task
                    .clone()
                    .ok_or(DispatchLedgerError::InvalidInput("missing_task"))?;
                DispatchRow {
                    id: req.id.clone(),
                    owner,
                    task,
                    repo: None,
                    pr: None,
                    head_sha: None,
                    state: DispatchState::InFlight,
                    next_check: None,
                    thread_id: None,
                    dod_profile: None,
                    created_at: stamp.clone(),
                    updated_at: stamp.clone(),
                }
            }
        };

        if let Some(owner) = req.owner {
            row.owner = owner;
        }
        if let Some(task) = cleaned_task {
            row.task = task;
        }
        if let Some(state) = req.state {
            row.state = state;
        }
        if let Some(next_check) = cleaned_next_check {
            row.next_check = next_check;
        }
        if let Some(repo) = cleaned_repo {
            row.repo = repo;
        }
        if let Some(pr) = cleaned_pr {
            row.pr = pr;
        }
        if let Some(head_sha) = cleaned_sha {
            row.head_sha = head_sha;
        }
        if let Some(thread_id) = cleaned_thread {
            row.thread_id = thread_id;
        }
        if let Some(dod_profile) = cleaned_profile {
            row.dod_profile = dod_profile;
        }

        let was_gated = old
            .as_ref()
            .is_some_and(|o| requires_evidence_gate(o.dod_profile.as_deref(), o.pr));
        let needs_gate = requires_evidence_gate(row.dod_profile.as_deref(), row.pr);
        if was_gated || needs_gate {
            let gated = self.evidence_gated_close_active(&mut doc, true)?;
            if gated {
                if was_gated && !needs_gate {
                    return Err(DispatchLedgerError::InvalidInput(
                        "cannot_drop_pr_evidence_requirement",
                    ));
                }
                let was_done = old.as_ref().is_some_and(|o| o.state == DispatchState::Done);
                let identity_changed = old.as_ref().is_none_or(|o| {
                    o.repo != row.repo
                        || o.pr != row.pr
                        || o.head_sha != row.head_sha
                        || o.dod_profile != row.dod_profile
                });
                let closing = row.state == DispatchState::Done
                    && needs_gate
                    && !(was_done && !identity_changed);
                if closing {
                    if was_done {
                        return Err(DispatchLedgerError::InvalidInput(
                            "cannot_change_done_evidence_identity",
                        ));
                    }
                    return Err(DispatchLedgerError::InvalidInput(
                        "evidence_gated_close_requires_gate_entry",
                    ));
                }
            }
        }
        row.updated_at = stamp.clone();

        let was_active = doc
            .rows
            .get(&req.id)
            .is_some_and(|existing| existing.state.is_active());
        if row.state.is_active() && !was_active {
            let active_count = doc.rows.values().filter(|r| r.state.is_active()).count();
            if active_count >= MAX_ACTIVE_ROWS {
                return Err(DispatchLedgerError::ActiveLimitReached);
            }
        }

        doc.rows.insert(req.id, row.clone());
        self.save_unlocked(&mut doc, &stamp)?;
        Ok(row)
    }

    /// Close an existing dispatch row as `done` or `cancelled`.
    pub fn close(
        &self,
        req: CloseDispatchRequest,
        now: DateTime<Utc>,
    ) -> Result<DispatchRow, DispatchLedgerError> {
        if !validate_dispatch_id(&req.id) {
            return Err(DispatchLedgerError::InvalidInput("invalid_id"));
        }
        let cleaned_next_check = match req.next_check {
            None => None,
            Some(None) => Some(None),
            Some(Some(ref s)) => Some(clean_and_redact_text(
                s,
                MAX_NEXT_CHECK_CHARS,
                true,
                "invalid_next_check",
            )?),
        };

        let _guard = self
            .guard
            .lock()
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let _os_lock = self.acquire_os_lock()?;
        let mut doc = self.load_unlocked()?;
        let stamp = format_utc_iso(now);

        let Some(existing_row) = doc.rows.get(&req.id).cloned() else {
            return Err(DispatchLedgerError::NotFound);
        };
        if !req.cancelled
            && requires_evidence_gate(existing_row.dod_profile.as_deref(), existing_row.pr)
            && self.evidence_gated_close_active(&mut doc, true)?
        {
            self.verify_gate_close_evidence(&existing_row, req.gate_entry)?;
        }
        let Some(row) = doc.rows.get_mut(&req.id) else {
            return Err(DispatchLedgerError::NotFound);
        };
        row.state = if req.cancelled {
            DispatchState::Cancelled
        } else {
            DispatchState::Done
        };
        if let Some(next_check) = cleaned_next_check {
            row.next_check = next_check;
        }
        row.updated_at = stamp.clone();
        let updated = row.clone();
        self.save_unlocked(&mut doc, &stamp)?;
        Ok(updated)
    }

    /// Prune closed rows, keeping at most `keep_closed` newest closed rows.
    pub fn prune(
        &self,
        keep_closed: Option<usize>,
        now: DateTime<Utc>,
    ) -> Result<usize, DispatchLedgerError> {
        let keep = keep_closed.unwrap_or(KEEP_CLOSED_DEFAULT);
        if keep > MAX_CLOSED_ROWS {
            return Err(DispatchLedgerError::InvalidInput("invalid_keep_closed"));
        }

        let _guard = self
            .guard
            .lock()
            .map_err(|_| DispatchLedgerError::StoreUnavailable)?;
        let _os_lock = self.acquire_os_lock()?;
        let mut doc = self.load_unlocked()?;
        let stamp = format_utc_iso(now);

        let removed = prune_closed_in_place(&mut doc, keep);
        self.save_unlocked(&mut doc, &stamp)?;
        Ok(removed)
    }
}

fn requires_evidence_gate(dod_profile: Option<&str>, pr: Option<u64>) -> bool {
    pr.is_some() || dod_profile.is_some_and(|p| p.eq_ignore_ascii_case("fw_pr"))
}

struct GateQueueConfig {
    queue_path: PathBuf,
    receipts_root: PathBuf,
    github_repo: String,
    slots: BTreeMap<String, String>,
}

struct BoundReceiptExpectations<'a> {
    receipt_head: &'a str,
    expected_digest: &'a str,
    cfg: &'a GateQueueConfig,
    pr: u64,
    pr_head: &'a str,
    entry_base: &'a str,
    entry_merge: &'a str,
    entry_slot: &'a str,
    required_suite: &'a str,
}

fn is_windows_reserved_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_safe_path_str(value: &str) -> bool {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return false;
    }
    if value.starts_with(r"\\?\") || value.starts_with(r"\\.\") {
        return false;
    }
    let path = Path::new(value);
    for (idx, comp) in path.components().enumerate() {
        match comp {
            Component::Prefix(prefix) => {
                if idx != 0 {
                    return false;
                }
                let raw = prefix.as_os_str().to_string_lossy();
                let bytes = raw.as_bytes();
                if !(bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':') {
                    return false;
                }
            }
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
            Component::Normal(seg) => {
                let Some(s) = seg.to_str() else {
                    return false;
                };
                if s.is_empty()
                    || s.ends_with(' ')
                    || s.ends_with('.')
                    || s.contains(':')
                    || is_windows_reserved_name(s)
                {
                    return false;
                }
            }
        }
    }
    let mut comps = path.components();
    !matches!(comps.next(), Some(Component::Prefix(_)))
        || matches!(comps.next(), Some(Component::RootDir))
}

fn is_safe_absolute_path(value: &str) -> bool {
    if !is_safe_path_str(value) {
        return false;
    }
    let path = Path::new(value);
    path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
}

fn is_safe_relative_subpath(value: &str, allow_dot: bool) -> bool {
    if !is_safe_path_str(value) || value.starts_with('/') || value.starts_with('\\') {
        return false;
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return false;
    }
    let mut normal_count = 0usize;
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => return false,
            Component::CurDir => {}
            Component::Normal(_) => normal_count += 1,
        }
    }
    normal_count > 0 || allow_dot
}

fn is_valid_gate_slot(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !is_windows_reserved_name(value)
}

fn canonical_github_repo(value: &str) -> Option<&str> {
    if value.chars().any(char::is_control) {
        return None;
    }
    let trimmed = value.trim();
    let (owner, name) = trimmed.split_once('/')?;
    if name.contains('/') || owner.is_empty() || name.is_empty() {
        return None;
    }
    if owner == "." || owner == ".." || name == "." || name == ".." {
        return None;
    }
    let owner_ok = owner
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    let name_ok = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    (owner_ok && name_ok).then_some(trimmed)
}

fn is_full_sha(value: &str) -> bool {
    (value.len() == FULL_GIT_SHA1_CHARS || value.len() == FULL_GIT_SHA256_CHARS)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_valid_sha_prefix(value: &str) -> bool {
    (MIN_GATE_SHA_PREFIX_CHARS..=FULL_GIT_SHA256_CHARS).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sha_matches(full: &str, expected: &str) -> bool {
    if !is_full_sha(full) || !is_valid_sha_prefix(expected) {
        return false;
    }
    let full_lower = full.to_ascii_lowercase();
    let expected_lower = expected.to_ascii_lowercase();
    if is_full_sha(&expected_lower) {
        full_lower == expected_lower
    } else {
        full_lower.starts_with(&expected_lower)
    }
}

fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

fn resolve_contained_receipt_paths(
    receipts_root: &Path,
    receipt_str: &str,
) -> Result<(PathBuf, PathBuf), DispatchLedgerError> {
    if !is_safe_absolute_path(receipt_str) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let receipt_path = PathBuf::from(receipt_str);
    verify_parent_no_reparse(&receipt_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
    if !regular_exists_no_follow(&receipt_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let canonical_receipt = std::fs::canonicalize(&receipt_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
    if !canonical_receipt.starts_with(receipts_root) || canonical_receipt == receipts_root {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    let mut sidecar_os = receipt_path.as_os_str().to_os_string();
    sidecar_os.push(GATE_SIDECAR_SUFFIX);
    let sidecar_path = PathBuf::from(sidecar_os);
    verify_parent_no_reparse(&sidecar_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
    if !regular_exists_no_follow(&sidecar_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let canonical_sidecar = std::fs::canonicalize(&sidecar_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
    if !canonical_sidecar.starts_with(receipts_root) || canonical_sidecar == receipts_root {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    Ok((receipt_path, sidecar_path))
}

fn parse_suite_counts(obj: &serde_json::Map<String, Value>) -> Option<(u64, u64, u64)> {
    let ran = obj.get("ran").and_then(Value::as_u64)?;
    let failed = obj.get("failed").and_then(Value::as_u64)?;
    let skipped = obj.get("skipped").and_then(Value::as_u64)?;
    (skipped <= ran).then_some((ran, failed, skipped))
}

fn validate_passed_receipt(
    receipt_val: &Value,
    required_suite: &str,
) -> Result<String, DispatchLedgerError> {
    let Some(obj) = receipt_val.as_object() else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    let Some(head) = obj
        .get("head")
        .and_then(Value::as_str)
        .filter(|h| is_full_sha(h))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if obj.get("dirty").and_then(Value::as_bool) != Some(false) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if obj.get("status").and_then(Value::as_str) != Some("passed") {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if let Some(caches) = obj.get("new_bytecode_caches")
        && caches.as_array().is_none_or(|a| !a.is_empty())
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if let Some(files) = obj.get("new_bytecode_files")
        && files.as_array().is_none_or(|a| !a.is_empty())
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if let Some(err) = obj.get("bytecode_scan_error")
        && !err.is_null()
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(selected_arr) = obj.get("selected_suites").and_then(Value::as_array) else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if selected_arr.is_empty() {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let mut selected_set = std::collections::BTreeSet::new();
    for item in selected_arr {
        let Some(suite) = item.as_str() else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        if !VALID_GATE_SUITES.contains(&suite) || !selected_set.insert(suite) {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        }
    }
    if !selected_set.contains(required_suite) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    if let Some(lane_val) = obj.get("core_lane") {
        let Some(lane) = lane_val.as_str() else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        if lane == FULL_CORE_LANE {
            if !selected_set.contains("core") {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            if let Some(count_val) = obj.get("changed_path_count")
                && !count_val.is_null()
                && count_val.as_u64().is_none()
            {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
        } else if FAST_CORE_LANES.contains(&lane) {
            if selected_arr.len() != 1 || selected_arr[0].as_str() != Some("core") {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            let count_ok = obj
                .get("changed_path_count")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > 0);
            let base_ok = obj
                .get("core_pr_base")
                .and_then(Value::as_str)
                .is_some_and(is_full_sha);
            let head_ok = obj
                .get("core_pr_head")
                .and_then(Value::as_str)
                .is_some_and(is_full_sha);
            if !count_ok || !base_ok || !head_ok {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
        } else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        }
    }

    let Some(suites_obj) = obj.get("suites").and_then(Value::as_object) else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    let Some((ran, failed, skipped)) = suites_obj
        .get(required_suite)
        .and_then(Value::as_object)
        .and_then(parse_suite_counts)
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if failed != 0 || ran.saturating_sub(skipped) == 0 {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    if let Some(modules_val) = obj.get("modules") {
        let Some(modules) = modules_val.as_array() else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        let mut recomputed: BTreeMap<&str, (u64, u64, u64)> =
            selected_set.iter().map(|&s| (s, (0, 0, 0))).collect();
        for module in modules {
            let Some(m_obj) = module.as_object() else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            let Some(m_suite) = m_obj.get("suite").and_then(Value::as_str) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            if !selected_set.contains(m_suite) {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            if m_obj.get("status").and_then(Value::as_str) != Some("passed") {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            let Some((m_ran, m_failed, m_skipped)) = parse_suite_counts(m_obj) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            if m_failed != 0 {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
            let Some(entry) = recomputed.get_mut(m_suite) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            let Some(next_ran) = entry.0.checked_add(m_ran) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            let Some(next_failed) = entry.1.checked_add(m_failed) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            let Some(next_skipped) = entry.2.checked_add(m_skipped) else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            *entry = (next_ran, next_failed, next_skipped);
        }
        for (&suite, &expected_totals) in &recomputed {
            let Some(declared) = suites_obj
                .get(suite)
                .and_then(Value::as_object)
                .and_then(parse_suite_counts)
            else {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            };
            if declared != expected_totals {
                return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
            }
        }
    }

    Ok(head.to_ascii_lowercase())
}

fn validate_bound_sidecar(
    sidecar_val: &Value,
    receipt_val: &Value,
    expect: &BoundReceiptExpectations<'_>,
) -> Result<(), DispatchLedgerError> {
    let Some(sidecar) = sidecar_val.as_object() else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    // Legacy verdict fields carried by every gate_receipt sidecar.
    let verdict_ok = sidecar.get("status").and_then(Value::as_str) == Some("complete")
        && sidecar.get("receipt_status").and_then(Value::as_str) == Some("passed")
        && sidecar.get("dirty").and_then(Value::as_bool) == Some(false)
        && sidecar.get("error").is_none_or(Value::is_null)
        && sidecar
            .get("head")
            .and_then(Value::as_str)
            .is_some_and(|h| h.eq_ignore_ascii_case(expect.receipt_head));
    if !verdict_ok {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    // Strict versioned binding (no legacy sidecars).
    if sidecar.get("schema_version").and_then(Value::as_u64) != Some(GATE_SIDECAR_SCHEMA_VERSION) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_digest) = sidecar.get("receipt_sha256").and_then(Value::as_str) else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if sidecar_digest.len() != FULL_GIT_SHA256_CHARS
        || !sidecar_digest.bytes().all(|b| b.is_ascii_hexdigit())
        || !sidecar_digest.eq_ignore_ascii_case(expect.expected_digest)
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_repo) = sidecar
        .get("repo")
        .and_then(Value::as_str)
        .and_then(canonical_github_repo)
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if !sidecar_repo.eq_ignore_ascii_case(&expect.cfg.github_repo) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    if sidecar.get("pr").and_then(Value::as_u64) != Some(expect.pr) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_pr_head) = sidecar
        .get("pr_head")
        .and_then(Value::as_str)
        .filter(|h| is_full_sha(h))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if !sha_matches(sidecar_pr_head, expect.pr_head) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_base) = sidecar
        .get("tested_base")
        .and_then(Value::as_str)
        .filter(|b| is_full_sha(b))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if !sha_matches(sidecar_base, expect.entry_base) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_merge) = sidecar
        .get("tested_merge")
        .and_then(Value::as_str)
        .filter(|m| is_full_sha(m))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if !sidecar_merge.eq_ignore_ascii_case(expect.receipt_head)
        || !sha_matches(sidecar_merge, expect.entry_merge)
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(sidecar_slot) = sidecar
        .get("slot")
        .and_then(Value::as_str)
        .filter(|s| is_valid_gate_slot(s))
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    if sidecar_slot != expect.entry_slot
        || expect.cfg.slots.get(sidecar_slot).map(String::as_str) != Some(expect.required_suite)
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let Some(req_scope) = sidecar
        .get("required_suite_scope")
        .and_then(Value::as_object)
    else {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    };
    let scope_suites = req_scope.get("suites").and_then(Value::as_array);
    let scope_complete = req_scope.get("complete").and_then(Value::as_bool);
    if req_scope.len() != 2
        || scope_complete != Some(true)
        || scope_suites.is_none_or(|arr| {
            arr.len() != 1 || arr[0].as_str() != Some(expect.required_suite)
        })
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    let receipt_lane = receipt_val
        .get("core_lane")
        .and_then(Value::as_str)
        .unwrap_or(FULL_CORE_LANE);
    if FAST_CORE_LANES.contains(&receipt_lane) {
        let Some(changed_path_count) = receipt_val
            .get("changed_path_count")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        let core_base_ok = receipt_val
            .get("core_pr_base")
            .and_then(Value::as_str)
            .is_some_and(|b| b.eq_ignore_ascii_case(sidecar_base));
        let core_head_ok = receipt_val
            .get("core_pr_head")
            .and_then(Value::as_str)
            .is_some_and(|h| h.eq_ignore_ascii_case(sidecar_pr_head));
        let Some(sidecar_scope) = sidecar.get("suite_scope").and_then(Value::as_object) else {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        };
        let scope_selected_ok = sidecar_scope
            .get("selected_suites")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.len() == 1 && arr[0].as_str() == Some("core"));
        let scope_kind_ok = sidecar_scope.get("kind").and_then(Value::as_str) == Some("fast_core");
        let scope_changed_gui_ok =
            sidecar_scope.get("changed_gui").and_then(Value::as_bool) == Some(false);
        let scope_lane_ok =
            sidecar_scope.get("core_lane").and_then(Value::as_str) == Some(receipt_lane);
        let scope_count_ok = sidecar_scope
            .get("changed_path_count")
            .and_then(Value::as_u64)
            == Some(changed_path_count);
        let scope_base_ok = sidecar_scope
            .get("core_pr_base")
            .and_then(Value::as_str)
            .is_some_and(|b| b.eq_ignore_ascii_case(sidecar_base));
        let scope_head_ok = sidecar_scope
            .get("core_pr_head")
            .and_then(Value::as_str)
            .is_some_and(|h| h.eq_ignore_ascii_case(sidecar_pr_head));
        let scope_modules_ok = match receipt_val.get("modules").and_then(Value::as_array) {
            Some(modules) => sidecar_scope
                .get("module_counts")
                .and_then(Value::as_object)
                .is_some_and(|mc| {
                    mc.len() == 1
                        && mc.get("core").and_then(Value::as_u64) == Some(modules.len() as u64)
                }),
            None => sidecar_scope
                .get("module_counts")
                .and_then(Value::as_object)
                .is_none_or(|mc| {
                    mc.len() == 1 && mc.get("core").and_then(Value::as_u64).is_some_and(|n| n > 0)
                }),
        };
        if !core_base_ok
            || !core_head_ok
            || !scope_selected_ok
            || !scope_kind_ok
            || !scope_changed_gui_ok
            || !scope_lane_ok
            || !scope_count_ok
            || !scope_base_ok
            || !scope_head_ok
            || !scope_modules_ok
        {
            return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
        }
    } else if sidecar
        .get("suite_scope")
        .and_then(Value::as_object)
        .and_then(|s| s.get("kind"))
        .and_then(Value::as_str)
        == Some("fast_core")
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    Ok(())
}

fn bound_closed_rows(doc: &mut DispatchLedgerDocument) {
    let _ = prune_closed_in_place(doc, MAX_CLOSED_ROWS);
}

fn prune_closed_in_place(doc: &mut DispatchLedgerDocument, keep: usize) -> usize {
    let mut closed: Vec<(String, String)> = doc
        .rows
        .values()
        .filter(|r| r.state.is_closed())
        .map(|r| (r.updated_at.clone(), r.id.clone()))
        .collect();
    if closed.len() <= keep {
        return 0;
    }
    closed.sort_by(|a, b| b.cmp(a));
    let mut removed = 0;
    for (_, id) in closed.into_iter().skip(keep) {
        if doc.rows.remove(&id).is_some() {
            removed += 1;
        }
    }
    removed
}

// ---- HTTP Route Handler ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LedgerQuery {
    active_only: bool,
    owner: Option<String>,
    include_markdown: bool,
    max_bytes: Option<usize>,
    include_dod_profiles: bool,
}

fn parse_bool_param(raw: &str) -> Option<bool> {
    match raw {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

fn parse_ledger_query(query: Option<&str>) -> Result<LedgerQuery, &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(LedgerQuery::default());
    };
    let mut out = LedgerQuery::default();
    let mut seen_active = false;
    let mut seen_owner = false;
    let mut seen_format = false;
    let mut seen_max_bytes = false;
    let mut seen_dod = false;

    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "active_only" => {
                if seen_active {
                    return Err("duplicate_query_parameter");
                }
                seen_active = true;
                out.active_only = parse_bool_param(value).ok_or("invalid_active_only")?;
            }
            "owner" => {
                if seen_owner {
                    return Err("duplicate_query_parameter");
                }
                seen_owner = true;
                if !validate_owner(value) {
                    return Err("invalid_owner");
                }
                out.owner = Some(value.to_owned());
            }
            "format" => {
                if seen_format {
                    return Err("duplicate_query_parameter");
                }
                seen_format = true;
                match value {
                    "json" => out.include_markdown = false,
                    "markdown" => out.include_markdown = true,
                    _ => return Err("invalid_format"),
                }
            }
            "max_bytes" => {
                if seen_max_bytes {
                    return Err("duplicate_query_parameter");
                }
                seen_max_bytes = true;
                let parsed = value.parse::<usize>().map_err(|_| "invalid_max_bytes")?;
                if !(RENDER_BYTES_MIN..=RENDER_BYTES_MAX).contains(&parsed) {
                    return Err("invalid_max_bytes");
                }
                out.max_bytes = Some(parsed);
            }
            "include_dod_profiles" => {
                if seen_dod {
                    return Err("duplicate_query_parameter");
                }
                seen_dod = true;
                out.include_dod_profiles =
                    parse_bool_param(value).ok_or("invalid_include_dod_profiles")?;
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok(out)
}

fn error_response(err: DispatchLedgerError) -> Response {
    match err {
        DispatchLedgerError::InvalidInput(code) => error(400, code),
        DispatchLedgerError::NotFound => error(404, "not_found"),
        DispatchLedgerError::ActiveLimitReached => error(409, "active_limit_reached"),
        DispatchLedgerError::StoreUnavailable => error(503, "dispatch_ledger_unavailable"),
    }
}

/// Handle `GET`, `HEAD`, `POST`, and `PATCH /v1/dispatch/ledger` after bearer auth preflight.
pub(crate) fn respond_dispatch_ledger(
    head: &Head<'_>,
    store: Option<&DispatchLedgerStore>,
    skill_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "dispatch_ledger_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => {
            let query = match parse_ledger_query(head.query) {
                Ok(q) => q,
                Err(code) => return error(400, code),
            };
            let doc = match store.load() {
                Ok(doc) => doc,
                Err(err) => return error_response(err),
            };
            let active_count = doc.rows.values().filter(|r| r.state.is_active()).count();
            let closed_count = doc.rows.len().saturating_sub(active_count);
            let rows = list_rows(&doc, query.active_only, query.owner.as_deref());
            let mut body = json!({
                "schema_version": SCHEMA_VERSION,
                "ledger_schema": doc.schema,
                "updated_at": doc.updated_at,
                "active_count": active_count,
                "closed_count": closed_count,
                "rows": rows,
            });
            if query.include_markdown {
                match render_markdown(&doc, query.max_bytes) {
                    Ok(md) => {
                        let md_bytes = md.len();
                        if let Some(map) = body.as_object_mut() {
                            map.insert("markdown".to_owned(), Value::String(md));
                            map.insert("markdown_bytes".to_owned(), json!(md_bytes));
                        }
                    }
                    Err(err) => return error_response(err),
                }
            }
            if query.include_dod_profiles {
                let profiles = match store.load_dod_profiles(skill_dir) {
                    Ok(p) => p,
                    Err(err) => return error_response(err),
                };
                let profiles_value = match serde_json::to_value(&profiles) {
                    Ok(v) => v,
                    Err(_) => return error(500, "serialization_failed"),
                };
                if let Some(map) = body.as_object_mut() {
                    map.insert("dod_profiles".to_owned(), profiles_value);
                }
            }
            json_response(200, &body)
        }
        "POST" => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unexpected_query_parameter");
            }
            let parsed = match parse_strict(
                head.body,
                Limits {
                    max_bytes: MAX_DISPATCH_LEDGER_BODY_BYTES,
                    max_depth: MAX_JSON_DEPTH,
                },
            ) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_json"),
            };
            let payload: PostLedgerPayload = match serde_json::from_value(parsed) {
                Ok(p) => p,
                Err(_) => return error(400, "invalid_payload"),
            };
            let action = payload.action.as_deref().unwrap_or("upsert");
            match action {
                "upsert" => {
                    if payload.cancelled.is_some()
                        || payload.keep_closed.is_some()
                        || payload.gate_entry.is_some()
                    {
                        return error(400, "invalid_payload");
                    }
                    let Some(id) = payload.id else {
                        return error(400, "missing_id");
                    };
                    let req = UpsertDispatchRequest {
                        id,
                        owner: payload.owner,
                        task: payload.task,
                        state: payload.state,
                        next_check: payload.next_check,
                        repo: payload.repo,
                        pr: payload.pr,
                        head_sha: payload.head_sha,
                        thread_id: payload.thread_id,
                        dod_profile: payload.dod_profile,
                    };
                    match store.upsert(req, now) {
                        Ok(row) => json_response(
                            200,
                            &json!({
                                "schema_version": SCHEMA_VERSION,
                                "ok": true,
                                "row": row,
                            }),
                        ),
                        Err(err) => error_response(err),
                    }
                }
                "close" => {
                    if payload.owner.is_some()
                        || payload.task.is_some()
                        || payload.state.is_some()
                        || payload.repo.is_some()
                        || payload.pr.is_some()
                        || payload.head_sha.is_some()
                        || payload.thread_id.is_some()
                        || payload.dod_profile.is_some()
                        || payload.keep_closed.is_some()
                    {
                        return error(400, "invalid_payload");
                    }
                    let Some(id) = payload.id else {
                        return error(400, "missing_id");
                    };
                    let req = CloseDispatchRequest {
                        id,
                        cancelled: payload.cancelled.unwrap_or(false),
                        next_check: payload.next_check,
                        gate_entry: payload.gate_entry,
                    };
                    match store.close(req, now) {
                        Ok(row) => json_response(
                            200,
                            &json!({
                                "schema_version": SCHEMA_VERSION,
                                "ok": true,
                                "row": row,
                            }),
                        ),
                        Err(err) => error_response(err),
                    }
                }
                "prune" => {
                    if payload.id.is_some()
                        || payload.owner.is_some()
                        || payload.task.is_some()
                        || payload.state.is_some()
                        || payload.next_check.is_some()
                        || payload.repo.is_some()
                        || payload.pr.is_some()
                        || payload.head_sha.is_some()
                        || payload.thread_id.is_some()
                        || payload.dod_profile.is_some()
                        || payload.cancelled.is_some()
                        || payload.gate_entry.is_some()
                    {
                        return error(400, "invalid_payload");
                    }
                    match store.prune(payload.keep_closed, now) {
                        Ok(removed) => json_response(
                            200,
                            &json!({
                                "schema_version": SCHEMA_VERSION,
                                "ok": true,
                                "removed": removed,
                            }),
                        ),
                        Err(err) => error_response(err),
                    }
                }
                _ => error(400, "invalid_action"),
            }
        }
        "PATCH" => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unexpected_query_parameter");
            }
            let parsed = match parse_strict(
                head.body,
                Limits {
                    max_bytes: MAX_DISPATCH_LEDGER_BODY_BYTES,
                    max_depth: MAX_JSON_DEPTH,
                },
            ) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_json"),
            };
            let req: UpsertDispatchRequest = match serde_json::from_value(parsed) {
                Ok(r) => r,
                Err(_) => return error(400, "invalid_payload"),
            };
            match store.upsert(req, now) {
                Ok(row) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "row": row,
                    }),
                ),
                Err(err) => error_response(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(DISPATCH_LEDGER_ALLOW)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::{create_dir_redirect, temp_root};
    use chrono::TimeZone;

    fn sample_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
    }

    #[test]
    fn upsert_query_close_and_prune_round_trip() {
        let dir = temp_root("fw-dispatch-ledger");
        let store = DispatchLedgerStore::new(&dir);
        let now = sample_now();

        let created = store
            .upsert(
                UpsertDispatchRequest {
                    id: "pr-1480".into(),
                    owner: Some("neon".into()),
                    task: Some("Port dispatch ledger to Rust".into()),
                    state: None,
                    next_check: Some(Some("wait for clippy".into())),
                    repo: Some(Some("AriJaeKim/fleet-watch".into())),
                    pr: Some(Some(1480)),
                    head_sha: Some(Some("ABCDEF1234567".into())),
                    thread_id: Some(Some("mcp:launch:abc-123".into())),
                    dod_profile: Some(Some("fw_pr".into())),
                },
                now,
            )
            .expect("upsert new row");
        assert_eq!(created.state, DispatchState::InFlight);
        assert_eq!(created.head_sha.as_deref(), Some("abcdef1234567"));
        assert_eq!(created.dod_profile.as_deref(), Some("fw_pr"));

        let updated = store
            .upsert(
                UpsertDispatchRequest {
                    id: "pr-1480".into(),
                    state: Some(DispatchState::AwaitingReview),
                    next_check: Some(Some(String::new())), // clears optional field
                    ..Default::default()
                },
                now + chrono::Duration::seconds(10),
            )
            .expect("update existing row");
        assert_eq!(updated.state, DispatchState::AwaitingReview);
        assert_eq!(updated.next_check, None);
        assert_eq!(updated.owner, "neon");

        let doc = store.load().expect("load ledger");
        let rows = list_rows(&doc, true, Some("neon"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "pr-1480");

        let md = render_markdown(&doc, None).expect("render markdown");
        assert!(md.contains("# Dispatch ledger"));
        assert!(md.contains("`pr-1480` **awaiting_review** neon: Port dispatch ledger to Rust"));
        assert!(md.contains("AriJaeKim/fleet-watch #1480 @abcdef1"));

        let closed = store
            .close(
                CloseDispatchRequest {
                    id: "pr-1480".into(),
                    cancelled: false,
                    next_check: Some(Some("merged".into())),
                    gate_entry: None,
                },
                now + chrono::Duration::seconds(20),
            )
            .expect("close row");
        assert_eq!(closed.state, DispatchState::Done);
        assert_eq!(closed.next_check.as_deref(), Some("merged"));

        let removed = store
            .prune(Some(0), now + chrono::Duration::seconds(30))
            .expect("prune closed rows");
        assert_eq!(removed, 1);
        assert!(store.load().expect("load after prune").rows.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_redacts_secrets_and_validates_fields() {
        let dir = temp_root("fw-dispatch-ledger-redact");
        let store = DispatchLedgerStore::new(&dir);
        let now = sample_now();

        let fake_openai_token = format!("{}{}", "sk-proj-", "abcdefghijklmnopqrstuvwxyz123456");
        let row = store
            .upsert(
                UpsertDispatchRequest {
                    id: "sec-1".into(),
                    owner: Some("worker".into()),
                    task: Some(format!("Check token {fake_openai_token}")),
                    next_check: Some(Some("Authorization: Bearer supersecretvalue1234567890".into())),
                    ..Default::default()
                },
                now,
            )
            .expect("upsert with secret text");
        assert!(!row.task.contains("abcdefghijklmnopqrstuvwxyz123456"));
        assert!(!row.next_check.as_deref().unwrap_or("").contains("supersecretvalue"));

        let bad_id = store.upsert(
            UpsertDispatchRequest {
                id: "../escape".into(),
                owner: Some("worker".into()),
                task: Some("bad".into()),
                ..Default::default()
            },
            now,
        );
        assert_eq!(bad_id, Err(DispatchLedgerError::InvalidInput("invalid_id")));

        let bad_sha = store.upsert(
            UpsertDispatchRequest {
                id: "ok-id".into(),
                owner: Some("worker".into()),
                task: Some("bad sha".into()),
                head_sha: Some(Some("not-hex!".into())),
                ..Default::default()
            },
            now,
        );
        assert_eq!(
            bad_sha,
            Err(DispatchLedgerError::InvalidInput("invalid_head_sha"))
        );

        let missing_owner = store.upsert(
            UpsertDispatchRequest {
                id: "new-no-owner".into(),
                task: Some("task only".into()),
                ..Default::default()
            },
            now,
        );
        assert_eq!(
            missing_owner,
            Err(DispatchLedgerError::InvalidInput("missing_owner"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_row_cap_and_reparse_fail_closed() {
        let dir = temp_root("fw-dispatch-ledger-bounds");
        let store = DispatchLedgerStore::new(&dir);
        let now = sample_now();
        let mut doc = DispatchLedgerDocument::default();
        let stamp = format_utc_iso(now);
        for idx in 0..MAX_ACTIVE_ROWS {
            let id = format!("row-{idx:03}");
            doc.rows.insert(
                id.clone(),
                DispatchRow {
                    id,
                    owner: "neon".into(),
                    task: "active".into(),
                    repo: None,
                    pr: None,
                    head_sha: None,
                    state: DispatchState::InFlight,
                    next_check: None,
                    thread_id: None,
                    dod_profile: None,
                    created_at: stamp.clone(),
                    updated_at: stamp.clone(),
                },
            );
        }
        let bytes = serde_json::to_vec_pretty(&doc).unwrap();
        std::fs::write(store.path(), bytes).unwrap();

        let err = store.upsert(
            UpsertDispatchRequest {
                id: "row-overflow".into(),
                owner: Some("neon".into()),
                task: Some("too many".into()),
                ..Default::default()
            },
            now,
        );
        assert_eq!(err, Err(DispatchLedgerError::ActiveLimitReached));

        // Reparse / junction directory must fail closed.
        let target = temp_root("fw-dispatch-target");
        let link = dir.join("redirected");
        if create_dir_redirect(&link, &target).is_ok() {
            let redirected_store = DispatchLedgerStore::new(&link);
            assert_eq!(
                redirected_store.load(),
                Err(DispatchLedgerError::StoreUnavailable)
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn dod_profiles_defaults_overrides_and_validation() {
        let defaults = resolve_dod_profiles(&json!({})).expect("default profiles");
        assert!(defaults.contains_key("fw_pr"));
        assert!(defaults.contains_key("fw_install"));
        assert!(defaults.contains_key("blind_review"));
        assert!(defaults.contains_key("research_spec"));

        let md = format_dod_markdown("blind_review", &defaults["blind_review"]);
        assert!(md.starts_with("**Definition of done (`blind_review`)**\n\n- [ ] "));

        let custom = resolve_dod_profiles(&json!({
            "dod_profiles": {
                "custom_gate": {
                    "checklist": ["  Run targeted tests.  ", "Verify zero warnings."]
                }
            }
        }))
        .expect("custom profile");
        assert_eq!(
            custom["custom_gate"].checklist,
            vec!["Run targeted tests.", "Verify zero warnings."]
        );

        assert!(resolve_dod_profiles(&json!({
            "dod_profiles": { "BadName": { "checklist": ["ok"] } }
        }))
        .is_err());
        assert!(resolve_dod_profiles(&json!({
            "dod_profiles": { "good_name": { "checklist": [] } }
        }))
        .is_err());
        assert!(resolve_dod_profiles(&json!({
            "dod_profiles": { "good_name": { "checklist": ["line1\nline2"] } }
        }))
        .is_err());
        assert!(resolve_dod_profiles(&json!({
            "dod_profiles": { "good_name": { "checklist": ["ok"], "extra": true } }
        }))
        .is_err());
    }

    #[test]
    fn http_route_enforces_bearer_auth_methods_and_round_trip() {
        use crate::http::{BearerToken, Snapshot, route_with_dispatch_ledger};

        let dir = temp_root("fw-dispatch-http");
        let store = DispatchLedgerStore::new(&dir);
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let status = json!({"ok": true});
        let providers = json!({"providers": []});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let now = sample_now();

        // Fail closed without configured token or missing Authorization header.
        let req_no_auth = b"GET /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_eq!(
            route_with_dispatch_ledger(req_no_auth, &snap, Some(&store), None, now).status,
            401
        );
        assert_eq!(
            route_with_dispatch_ledger(req_no_auth, &snap, Some(&store), Some(&token), now).status,
            401
        );

        // Wrong method returns 405 after auth.
        let req_del = b"DELETE /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n";
        assert_eq!(
            route_with_dispatch_ledger(req_del, &snap, Some(&store), Some(&token), now).status,
            405
        );

        // POST upsert with secret in task -> 200 and redacted.
        let fake_ant_token = format!("{}{}", "sk-ant-api03-", "1234567890abcdef123456");
        let body = serde_json::to_vec(&json!({
            "id": "mig-4",
            "owner": "neon",
            "task": format!("Migrate ledger {fake_ant_token}"),
            "repo": "AriJaeKim/fleet-watch",
            "pr": 1480,
            "dod_profile": "fw_pr"
        }))
        .unwrap();
        let post_req = format!(
            "POST /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            String::from_utf8(body).unwrap()
        );
        let post_resp = route_with_dispatch_ledger(
            post_req.as_bytes(),
            &snap,
            Some(&store),
            Some(&token),
            now,
        );
        assert_eq!(post_resp.status, 200);
        let post_json: Value = serde_json::from_slice(&post_resp.body).unwrap();
        assert_eq!(post_json["ok"], true);
        assert!(!post_json["row"]["task"].as_str().unwrap().contains("1234567890abcdef123456"));

        // GET with format=markdown & include_dod_profiles=true.
        let get_req = b"GET /v1/dispatch/ledger?active_only=true&owner=neon&format=markdown&include_dod_profiles=true HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n";
        let get_resp =
            route_with_dispatch_ledger(get_req, &snap, Some(&store), Some(&token), now);
        assert_eq!(get_resp.status, 200);
        let get_json: Value = serde_json::from_slice(&get_resp.body).unwrap();
        assert_eq!(get_json["active_count"], 1);
        assert!(get_json["markdown"].as_str().unwrap().contains("`mig-4`"));
        assert!(get_json["dod_profiles"]["fw_pr"]["checklist"].is_array());

        // Unknown field in PATCH -> 400.
        let bad_patch_body = br#"{"id":"mig-4","unknown_key":1}"#;
        let bad_patch = format!(
            "PATCH /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{}",
            bad_patch_body.len(),
            std::str::from_utf8(bad_patch_body).unwrap()
        );
        assert_eq!(
            route_with_dispatch_ledger(
                bad_patch.as_bytes(),
                &snap,
                Some(&store),
                Some(&token),
                now
            )
            .status,
            400
        );

        // Close missing ID -> 404.
        let close_missing_body = br#"{"action":"close","id":"does-not-exist"}"#;
        let close_missing = format!(
            "POST /v1/dispatch/ledger HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{}",
            close_missing_body.len(),
            std::str::from_utf8(close_missing_body).unwrap()
        );
        assert_eq!(
            route_with_dispatch_ledger(
                close_missing.as_bytes(),
                &snap,
                Some(&store),
                Some(&token),
                now
            )
            .status,
            404
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct GateFixture {
        dir: PathBuf,
        skill_dir: PathBuf,
        state_root: PathBuf,
        receipts_dir: PathBuf,
        store: DispatchLedgerStore,
        pr_head: &'static str,
        base_sha: &'static str,
        merge_sha: &'static str,
    }

    struct BoundEvidenceSpec<'a> {
        receipt_path: &'a Path,
        entry_repo: &'a str,
        slot: &'a str,
        sidecar_repo: &'a str,
        sidecar_suite: &'a str,
        entry_base: &'a str,
        entry_merge: &'a str,
        sidecar_base: &'a str,
        sidecar_merge: &'a str,
        receipt_head: &'a str,
        queue_receipt_str: &'a str,
    }

    impl GateFixture {
        fn new(prefix: &str) -> Self {
            let dir = temp_root(prefix);
            let skill_dir = dir.join("skill");
            let state_root = skill_dir.join("daemon").join("gates");
            let receipts_dir = state_root.join("receipts");
            std::fs::create_dir_all(&receipts_dir).unwrap();

            let pr_head = "0123456789abcdef0123456789abcdef01234567";
            let base_sha = "1111111111111111111111111111111111111111";
            let merge_sha = "fedcba9876543210fedcba9876543210fedcba98";

            let store = DispatchLedgerStore::new(&dir).with_skill_dir(skill_dir.clone());
            let fixture = Self {
                dir,
                skill_dir,
                state_root,
                receipts_dir,
                store,
                pr_head,
                base_sha,
                merge_sha,
            };
            fixture.write_config(json!({
                "evidence_gated_close": true,
                "workflow_rules": {
                    "state_dir": null,
                    "state_subdir": "gates",
                    "slots": { "core": "core", "gui": "gui", "core_custom": "core" },
                    "gate_queue": {
                        "github_repo": "AriJaeKim/fleet-watch",
                        "queue_file": "queue.json",
                        "receipt_subdir": "receipts"
                    }
                }
            }));
            fixture.write_ledger("AriJaeKim/fleet-watch");
            fixture
        }

        fn write_config(&self, value: Value) {
            std::fs::write(
                self.skill_dir.join("config.json"),
                serde_json::to_vec_pretty(&value).unwrap(),
            )
            .unwrap();
        }

        fn write_ledger(&self, repo: &str) {
            let py_ledger = json!({
                "schema": 1,
                "updated_at": "2026-12-10T10:00:00Z",
                "evidence_gated_close": true,
                "rows": {
                    "pr-1482": {
                        "id": "pr-1482",
                        "owner": "neon",
                        "task": "Fix PR #1482 audit findings",
                        "repo": repo,
                        "pr": 1482,
                        "head_sha": self.pr_head,
                        "state": "awaiting_core",
                        "next_check": null,
                        "thread_id": null,
                        "dod_profile": "fw_pr",
                        "created_at": "2026-12-10T09:00:00Z",
                        "updated_at": "2026-12-10T10:00:00Z"
                    },
                    "note-1": {
                        "id": "note-1",
                        "owner": "neon",
                        "task": "Non-PR research note",
                        "repo": null,
                        "pr": null,
                        "head_sha": null,
                        "state": "in_flight",
                        "next_check": null,
                        "thread_id": null,
                        "dod_profile": "research_spec",
                        "created_at": "2026-12-10T09:00:00Z",
                        "updated_at": "2026-12-10T10:00:00Z"
                    }
                }
            });
            std::fs::write(
                self.store.path(),
                serde_json::to_vec_pretty(&py_ledger).unwrap(),
            )
            .unwrap();
        }

        fn write_bound_evidence(&self, spec: &BoundEvidenceSpec<'_>) {
            if let Some(parent) = spec.receipt_path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            let receipt_bytes = serde_json::to_vec(&json!({
                "head": spec.receipt_head,
                "status": "passed",
                "dirty": false,
                "selected_suites": [spec.sidecar_suite],
                "suites": {
                    spec.sidecar_suite: { "ran": 10, "failed": 0, "skipped": 0 }
                },
                "modules": [
                    {
                        "suite": spec.sidecar_suite,
                        "name": "unittest discovery",
                        "status": "passed",
                        "ran": 10,
                        "failed": 0,
                        "skipped": 0
                    }
                ],
                "new_bytecode_caches": [],
                "new_bytecode_files": [],
                "bytecode_scan_error": null
            }))
            .unwrap();
            std::fs::write(spec.receipt_path, &receipt_bytes).unwrap();
            let receipt_sha = hex::encode(Sha256::digest(&receipt_bytes));
            let mut sidecar_os = spec.receipt_path.as_os_str().to_os_string();
            sidecar_os.push(GATE_SIDECAR_SUFFIX);
            let sidecar_path = PathBuf::from(sidecar_os);
            std::fs::write(
                &sidecar_path,
                serde_json::to_vec(&json!({
                    "status": "complete",
                    "receipt_status": "passed",
                    "dirty": false,
                    "error": null,
                    "head": spec.receipt_head,
                    "schema_version": 1,
                    "repo": spec.sidecar_repo,
                    "pr": 1482,
                    "pr_head": self.pr_head,
                    "tested_base": spec.sidecar_base,
                    "tested_merge": spec.sidecar_merge,
                    "slot": spec.slot,
                    "required_suite_scope": {
                        "suites": [spec.sidecar_suite],
                        "complete": true
                    },
                    "receipt_sha256": receipt_sha
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                self.state_root.join("queue.json"),
                serde_json::to_vec(&json!({
                    "entries": [
                        {
                            "id": 77,
                            "pr": 1482,
                            "repo": spec.entry_repo,
                            "head": self.pr_head,
                            "slot": spec.slot,
                            "state": "passed",
                            "bound_run": true,
                            "sidecar_schema_version": 1,
                            "base": spec.entry_base,
                            "merge": spec.entry_merge,
                            "receipt": spec.queue_receipt_str
                        }
                    ]
                }))
                .unwrap(),
            )
            .unwrap();
        }
    }

    impl Drop for GateFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn evidence_gated_close_deserializes_python_ledger_and_enforces_gate_entry() {
        let fx = GateFixture::new("fw-dispatch-evidence-gate");
        let now = sample_now();

        let loaded = fx.store.load().expect("load python-written gated ledger");
        assert!(loaded.evidence_gated_close);
        assert_eq!(loaded.rows.len(), 2);

        // Upsert cannot transition an evidence-gated PR row to Done.
        assert_eq!(
            fx.store.upsert(
                UpsertDispatchRequest {
                    id: "pr-1482".into(),
                    state: Some(DispatchState::Done),
                    ..Default::default()
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput(
                "evidence_gated_close_requires_gate_entry"
            ))
        );

        // Upsert cannot drop PR evidence requirement once gated.
        assert_eq!(
            fx.store.upsert(
                UpsertDispatchRequest {
                    id: "pr-1482".into(),
                    pr: Some(None),
                    dod_profile: Some(None),
                    ..Default::default()
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput(
                "cannot_drop_pr_evidence_requirement"
            ))
        );

        // Close without gate_entry fails on PR-backed row.
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: None,
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("missing_gate_entry"))
        );

        // Non-PR row without fw_pr closes as Done without gate_entry.
        let closed_note = fx
            .store
            .close(
                CloseDispatchRequest {
                    id: "note-1".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: None,
                },
                now,
            )
            .expect("non-PR row closes without gate_entry");
        assert_eq!(closed_note.state, DispatchState::Done);

        // Provision a bound CORE gate queue entry under `<state_root>/<receipt_subdir>`,
        // using a custom slot name mapped to `core` via `workflow_rules.slots`.
        let receipt_path = fx.receipts_dir.join("core-1482.json");
        let receipt_str = receipt_path.to_string_lossy().to_string();
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &receipt_path,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core_custom",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &receipt_str,
        });

        // Wrong entry ID is rejected.
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(99),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_entry_not_found"))
        );

        // Valid bound CORE entry allows closing as Done and preserves `evidence_gated_close: true`.
        let closed_pr = fx
            .store
            .close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: Some(Some("merged".into())),
                    gate_entry: Some(77),
                },
                now,
            )
            .expect("close with bound gate_entry");
        assert_eq!(closed_pr.state, DispatchState::Done);
        assert!(fx.store.load().unwrap().evidence_gated_close);
    }

    #[test]
    fn evidence_gated_close_refuses_wrong_github_repo() {
        let fx = GateFixture::new("fw-dispatch-wrong-repo");
        let now = sample_now();
        let receipt_path = fx.receipts_dir.join("core-1482.json");
        let receipt_str = receipt_path.to_string_lossy().to_string();

        // Queue entry repo differs from configured workflow_rules.gate_queue.github_repo.
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &receipt_path,
            entry_repo: "OtherOrg/other-repo",
            slot: "core",
            sidecar_repo: "OtherOrg/other-repo",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &receipt_str,
        });
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"))
        );

        // Ledger row repo differs from configured github_repo even when queue entry matches row.
        fx.write_ledger("OtherOrg/other-repo");
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"))
        );
    }

    #[test]
    fn evidence_gated_close_refuses_wrong_mapped_suite() {
        let fx = GateFixture::new("fw-dispatch-wrong-suite");
        let now = sample_now();
        let receipt_path = fx.receipts_dir.join("gui-1482.json");
        let receipt_str = receipt_path.to_string_lossy().to_string();

        // Map slot `core` -> `gui` in workflow_rules.slots: even though slot is named "core",
        // its resolved suite is "gui", not "core", so close must be refused.
        fx.write_config(json!({
            "evidence_gated_close": true,
            "workflow_rules": {
                "state_dir": null,
                "state_subdir": "gates",
                "slots": { "core": "gui" },
                "gate_queue": {
                    "github_repo": "AriJaeKim/fleet-watch",
                    "queue_file": "queue.json",
                    "receipt_subdir": "receipts"
                }
            }
        }));
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &receipt_path,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "gui",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &receipt_str,
        });
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"))
        );
    }

    #[test]
    fn evidence_gated_close_refuses_out_of_tree_and_relative_receipt_paths() {
        let fx = GateFixture::new("fw-dispatch-receipt-containment");
        let now = sample_now();

        // 1. Out-of-tree absolute path (sibling outside `<state_root>/<receipt_subdir>`).
        let outside_receipt = fx.dir.join("outside-receipt.json");
        let outside_str = outside_receipt.to_string_lossy().to_string();
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &outside_receipt,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &outside_str,
        });
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // 2. Parent traversal (`..`) from receipts_dir to outside file.
        let traversal_str = fx
            .receipts_dir
            .join("..")
            .join("..")
            .join("..")
            .join("outside-receipt.json")
            .to_string_lossy()
            .to_string();
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &outside_receipt,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &traversal_str,
        });
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // 3. Relative path (must never resolve against daemon CWD).
        let valid_receipt = fx.receipts_dir.join("core-1482.json");
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &valid_receipt,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: "receipts/core-1482.json",
        });
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );
    }

    #[test]
    fn evidence_gated_close_refuses_mismatched_base_and_merge_commits() {
        let fx = GateFixture::new("fw-dispatch-commit-mismatch");
        let now = sample_now();
        let receipt_path = fx.receipts_dir.join("core-1482.json");
        let receipt_str = receipt_path.to_string_lossy().to_string();
        let other_sha = "2222222222222222222222222222222222222222";

        // Mismatched `tested_base` between queue entry and sidecar.
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &receipt_path,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: other_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &receipt_str,
        });
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // Mismatched `tested_merge` between queue entry and sidecar.
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &receipt_path,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: other_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &receipt_str,
        });
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // Mismatched `tested_merge` vs receipt `head`.
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &receipt_path,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: other_sha,
            queue_receipt_str: &receipt_str,
        });
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );
    }

    #[test]
    fn evidence_gated_close_refuses_missing_or_malformed_gate_queue_config() {
        let fx = GateFixture::new("fw-dispatch-missing-config");
        let now = sample_now();
        let receipt_path = fx.receipts_dir.join("core-1482.json");
        let receipt_str = receipt_path.to_string_lossy().to_string();
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &receipt_path,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &receipt_str,
        });

        // Missing `workflow_rules.gate_queue` section fails closed (never falls back to defaults).
        fx.write_config(json!({
            "evidence_gated_close": true,
            "workflow_rules": {
                "state_subdir": "gates",
                "slots": { "core": "core" }
            }
        }));
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid"
            ))
        );

        // Missing `skill_dir` on store also fails closed when ledger is marked gated.
        let unattached = DispatchLedgerStore::new(&fx.dir);
        assert_eq!(
            unattached.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid"
            ))
        );
    }

    #[test]
    fn http_get_include_dod_profiles_loads_skill_dir_overrides() {
        use crate::http::{BearerToken, Snapshot, route_with_dispatch_ledger};

        let dir = temp_root("fw-dispatch-dod-override");
        let skill_dir = dir.join("skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("config.json"),
            serde_json::to_vec_pretty(&json!({
                "dod_profiles": {
                    "custom_release": {
                        "checklist": ["Run release smoke.", "Sign artifacts."]
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let store = DispatchLedgerStore::new(&dir).with_skill_dir(skill_dir.clone());
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let status = json!({"ok": true});
        let providers = json!({"providers": []});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let now = sample_now();

        let get_req = b"GET /v1/dispatch/ledger?include_dod_profiles=true HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n";
        let resp = route_with_dispatch_ledger(get_req, &snap, Some(&store), Some(&token), now);
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(
            body["dod_profiles"]["custom_release"]["checklist"],
            json!(["Run release smoke.", "Sign artifacts."])
        );
        assert!(body["dod_profiles"]["fw_pr"]["checklist"].is_array());

        // Malformed dod_profiles in config.json must fail closed with 400.
        std::fs::write(
            skill_dir.join("config.json"),
            br#"{"dod_profiles":{"InvalidName":{"checklist":["ok"]}}}"#,
        )
        .unwrap();
        let bad_resp = route_with_dispatch_ledger(get_req, &snap, Some(&store), Some(&token), now);
        assert_eq!(bad_resp.status, 400);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn evidence_gated_close_refuses_relative_and_traversal_state_dir() {
        let fx = GateFixture::new("fw-dispatch-relative-state-dir");
        let now = sample_now();
        let receipt_path = fx.receipts_dir.join("core-1482.json");
        let receipt_str = receipt_path.to_string_lossy().to_string();
        fx.write_bound_evidence(&BoundEvidenceSpec {
            receipt_path: &receipt_path,
            entry_repo: "AriJaeKim/fleet-watch",
            slot: "core",
            sidecar_repo: "AriJaeKim/fleet-watch",
            sidecar_suite: "core",
            entry_base: fx.base_sha,
            entry_merge: fx.merge_sha,
            sidecar_base: fx.base_sha,
            sidecar_merge: fx.merge_sha,
            receipt_head: fx.merge_sha,
            queue_receipt_str: &receipt_str,
        });

        // Relative state_dir must be rejected (never resolved relative to daemon CWD).
        fx.write_config(json!({
            "evidence_gated_close": true,
            "workflow_rules": {
                "state_dir": "relative/gates",
                "state_subdir": "gates",
                "slots": { "core": "core" },
                "gate_queue": {
                    "github_repo": "AriJaeKim/fleet-watch",
                    "queue_file": "queue.json",
                    "receipt_subdir": "receipts"
                }
            }
        }));
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid"
            ))
        );

        // Absolute state_dir containing `..` traversal must also be rejected.
        let traversal_state_dir = fx
            .state_root
            .join("..")
            .join("gates")
            .to_string_lossy()
            .to_string();
        fx.write_config(json!({
            "evidence_gated_close": true,
            "workflow_rules": {
                "state_dir": traversal_state_dir,
                "state_subdir": "gates",
                "slots": { "core": "core" },
                "gate_queue": {
                    "github_repo": "AriJaeKim/fleet-watch",
                    "queue_file": "queue.json",
                    "receipt_subdir": "receipts"
                }
            }
        }));
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid"
            ))
        );
    }

    #[test]
    fn evidence_gated_close_validates_selected_suites_core_lane_and_module_totals() {
        let fx = GateFixture::new("fw-dispatch-receipt-totals");
        let now = sample_now();
        let receipt_path = fx.receipts_dir.join("core-1482.json");
        let receipt_str = receipt_path.to_string_lossy().to_string();
        let write_custom_receipt = |receipt_json: Value| {
            let receipt_bytes = serde_json::to_vec(&receipt_json).unwrap();
            std::fs::write(&receipt_path, &receipt_bytes).unwrap();
            let receipt_sha = hex::encode(Sha256::digest(&receipt_bytes));
            let mut sidecar_os = receipt_path.as_os_str().to_os_string();
            sidecar_os.push(GATE_SIDECAR_SUFFIX);
            std::fs::write(
                PathBuf::from(sidecar_os),
                serde_json::to_vec(&json!({
                    "status": "complete",
                    "receipt_status": "passed",
                    "dirty": false,
                    "error": null,
                    "head": fx.merge_sha,
                    "schema_version": 1,
                    "repo": "AriJaeKim/fleet-watch",
                    "pr": 1482,
                    "pr_head": fx.pr_head,
                    "tested_base": fx.base_sha,
                    "tested_merge": fx.merge_sha,
                    "slot": "core",
                    "required_suite_scope": { "suites": ["core"], "complete": true },
                    "receipt_sha256": receipt_sha
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                fx.state_root.join("queue.json"),
                serde_json::to_vec(&json!({
                    "entries": [{
                        "id": 77,
                        "pr": 1482,
                        "repo": "AriJaeKim/fleet-watch",
                        "head": fx.pr_head,
                        "slot": "core",
                        "state": "passed",
                        "bound_run": true,
                        "sidecar_schema_version": 1,
                        "base": fx.base_sha,
                        "merge": fx.merge_sha,
                        "receipt": receipt_str
                    }]
                }))
                .unwrap(),
            )
            .unwrap();
        };

        // 1. Missing `selected_suites` must be rejected.
        write_custom_receipt(json!({
            "head": fx.merge_sha,
            "status": "passed",
            "dirty": false,
            "suites": { "core": { "ran": 10, "failed": 0, "skipped": 0 } },
            "new_bytecode_caches": [],
            "new_bytecode_files": [],
            "bytecode_scan_error": null
        }));
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // 2. Unknown `core_lane` must be rejected.
        write_custom_receipt(json!({
            "head": fx.merge_sha,
            "status": "passed",
            "dirty": false,
            "selected_suites": ["core"],
            "core_lane": "unknown_lane",
            "suites": { "core": { "ran": 10, "failed": 0, "skipped": 0 } },
            "modules": [
                { "suite": "core", "name": "unittest discovery", "status": "passed", "ran": 10, "failed": 0, "skipped": 0 }
            ],
            "new_bytecode_caches": [],
            "new_bytecode_files": [],
            "bytecode_scan_error": null
        }));
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // 3. Mismatched `modules[]` totals vs `suites.core` must be rejected.
        write_custom_receipt(json!({
            "head": fx.merge_sha,
            "status": "passed",
            "dirty": false,
            "selected_suites": ["core"],
            "core_lane": "full_core",
            "suites": { "core": { "ran": 10, "failed": 0, "skipped": 0 } },
            "modules": [
                { "suite": "core", "name": "unittest discovery", "status": "passed", "ran": 7, "failed": 0, "skipped": 0 }
            ],
            "new_bytecode_caches": [],
            "new_bytecode_files": [],
            "bytecode_scan_error": null
        }));
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );
    }

    #[test]
    fn evidence_gated_close_validates_fast_core_sidecar_scope_and_changed_path_count() {
        let fx = GateFixture::new("fw-dispatch-fast-core");
        let now = sample_now();
        let receipt_path = fx.receipts_dir.join("core-fast-1482.json");
        let receipt_str = receipt_path.to_string_lossy().to_string();

        let write_fast_pair = |changed_path_count: u64, sidecar_scope: Option<Value>| {
            let receipt_bytes = serde_json::to_vec(&json!({
                "head": fx.merge_sha,
                "status": "passed",
                "dirty": false,
                "selected_suites": ["core"],
                "core_lane": "fast_rust",
                "changed_path_count": changed_path_count,
                "core_pr_base": fx.base_sha,
                "core_pr_head": fx.pr_head,
                "suites": { "core": { "ran": 12, "failed": 0, "skipped": 0 } },
                "modules": [
                    { "suite": "core", "name": "cargo clippy", "status": "passed", "ran": 1, "failed": 0, "skipped": 0 },
                    { "suite": "core", "name": "cargo test", "status": "passed", "ran": 11, "failed": 0, "skipped": 0 }
                ],
                "new_bytecode_caches": [],
                "new_bytecode_files": [],
                "bytecode_scan_error": null
            }))
            .unwrap();
            std::fs::write(&receipt_path, &receipt_bytes).unwrap();
            let receipt_sha = hex::encode(Sha256::digest(&receipt_bytes));
            let mut sidecar = json!({
                "status": "complete",
                "receipt_status": "passed",
                "dirty": false,
                "error": null,
                "head": fx.merge_sha,
                "schema_version": 1,
                "repo": "AriJaeKim/fleet-watch",
                "pr": 1482,
                "pr_head": fx.pr_head,
                "tested_base": fx.base_sha,
                "tested_merge": fx.merge_sha,
                "slot": "core",
                "required_suite_scope": { "suites": ["core"], "complete": true },
                "receipt_sha256": receipt_sha
            });
            if let Some(scope) = sidecar_scope {
                sidecar
                    .as_object_mut()
                    .unwrap()
                    .insert("suite_scope".into(), scope);
            }
            let mut sidecar_os = receipt_path.as_os_str().to_os_string();
            sidecar_os.push(GATE_SIDECAR_SUFFIX);
            std::fs::write(
                PathBuf::from(sidecar_os),
                serde_json::to_vec(&sidecar).unwrap(),
            )
            .unwrap();
            std::fs::write(
                fx.state_root.join("queue.json"),
                serde_json::to_vec(&json!({
                    "entries": [{
                        "id": 77,
                        "pr": 1482,
                        "repo": "AriJaeKim/fleet-watch",
                        "head": fx.pr_head,
                        "slot": "core",
                        "state": "passed",
                        "bound_run": true,
                        "sidecar_schema_version": 1,
                        "base": fx.base_sha,
                        "merge": fx.merge_sha,
                        "receipt": receipt_str
                    }]
                }))
                .unwrap(),
            )
            .unwrap();
        };

        // 1. `changed_path_count == 0` must be rejected.
        write_fast_pair(
            0,
            Some(json!({
                "kind": "fast_core",
                "selected_suites": ["core"],
                "module_counts": { "core": 2 },
                "changed_gui": false,
                "core_lane": "fast_rust",
                "changed_path_count": 0,
                "core_pr_base": fx.base_sha,
                "core_pr_head": fx.pr_head
            })),
        );
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // 2. Missing sidecar `suite_scope` must be rejected for fast_core.
        write_fast_pair(3, None);
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // 3. Mismatched sidecar `suite_scope` (different core_lane) must be rejected.
        write_fast_pair(
            3,
            Some(json!({
                "kind": "fast_core",
                "selected_suites": ["core"],
                "module_counts": { "core": 2 },
                "changed_gui": false,
                "core_lane": "fast_docs",
                "changed_path_count": 3,
                "core_pr_base": fx.base_sha,
                "core_pr_head": fx.pr_head
            })),
        );
        assert_eq!(
            fx.store.close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            ),
            Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"))
        );

        // 4. Matching fast_core receipt + sidecar `suite_scope` + `changed_path_count > 0` passes.
        write_fast_pair(
            3,
            Some(json!({
                "kind": "fast_core",
                "selected_suites": ["core"],
                "module_counts": { "core": 2 },
                "changed_gui": false,
                "core_lane": "fast_rust",
                "changed_path_count": 3,
                "core_pr_base": fx.base_sha,
                "core_pr_head": fx.pr_head
            })),
        );
        let closed = fx
            .store
            .close(
                CloseDispatchRequest {
                    id: "pr-1482".into(),
                    cancelled: false,
                    next_check: None,
                    gate_entry: Some(77),
                },
                now,
            )
            .expect("matching fast_core bound receipt passes");
        assert_eq!(closed.state, DispatchState::Done);
    }

    #[test]
    fn read_skill_config_strips_utf8_bom() {
        let dir = temp_root("fw-dispatch-config-bom");
        let skill_dir = dir.join("skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let mut raw = vec![0xEF, 0xBB, 0xBF];
        raw.extend_from_slice(br#"{"dod_profiles":{"bom_profile":{"checklist":["Check BOM."]}}}"#);
        std::fs::write(skill_dir.join("config.json"), raw).unwrap();

        let store = DispatchLedgerStore::new(&dir).with_skill_dir(skill_dir);
        let profiles = store.load_dod_profiles(None).expect("load BOM config");
        assert_eq!(
            profiles.get("bom_profile").map(|p| p.checklist.as_slice()),
            Some(&["Check BOM.".to_owned()][..])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
