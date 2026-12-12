//! Coach Loop lessons API (`GET`/`HEAD /v1/coach/lessons`,
//! `POST /v1/coach/lessons/propose`, `POST /v1/coach/lessons/verify`).
//!
//! Replaces the legacy Python Coach lessons surface inside `fw-daemon` with zero
//! new dependencies:
//! - `GET`/`HEAD` is strictly read-only: never creates, migrates, or mutates Coach stores.
//! - `POST /v1/coach/lessons/propose` requires bearer auth, redacts secrets, enforces
//!   optional `expected_seq` CAS and bounded `audit_log` recording, and persists via
//!   sibling lock + atomic rename.
//! - `POST /v1/coach/lessons/verify` fails closed over loopback HTTP (`403
//!   pinned_verifier_required`) because the shared bearer token has no per-seat
//!   caller-bound principal; verification requires a pinned MCP server identity.
//! - Fail-closed path & reparse verification via [`crate::storage`].
//! - Bounded output (`MAX_LESSONS`, `MAX_CLAIM_CHARS`, `MAX_NOTE_CHARS`) with
//!   secret redaction via [`crate::harness_api::redact_text`].
//! - Missing stores report `available: false` with `null` counts (never fake `0`s);
//!   corrupt, oversized, or redirected stores fail closed (`503` over HTTP).
#![forbid(unsafe_code)]

use crate::{
    harness_api::redact_text,
    http::{Head, Response, SCHEMA_VERSION, error, json_response},
    storage::{
        atomic, invalid, lock, read, regular_exists_no_follow, verify_dir_no_reparse,
        verify_parent_no_reparse,
    },
};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsStr,
    fs::File,
    io,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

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
const COACH_SQLITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_COACH_SQLITE_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const PYTHON_COACH_SQLITE_SCRIPT: &str = r#"import json, sqlite3, sys
from pathlib import Path
p = Path(sys.argv[1]).absolute()
uri = p.as_uri() + "?mode=ro"
con = sqlite3.connect(uri, uri=True, timeout=2.0)
try:
    tables = {r[0] for r in con.execute("SELECT name FROM sqlite_master WHERE type='table'")}
    if "events" not in tables:
        print("null")
    else:
        rows = [
            {"id": int(r[0]), "lesson_id": str(r[1]), "seq": int(r[2]), "kind": str(r[3]), "payload": str(r[4])}
            for r in con.execute("SELECT id, lesson_id, seq, kind, payload FROM events ORDER BY id ASC LIMIT 10001")
        ]
        # Never hide a later rollback by replaying a truncated prefix.
        print(json.dumps(rows if len(rows) <= 10000 else None))
finally:
    con.close()"#;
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

/// Supported values for the optional `?state=` query filter on `GET /v1/coach/lessons`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LessonStateFilter {
    Active,
    Approved,
    L2Pending,
}

impl LessonStateFilter {
    /// Parse a `?state=` query value (`active`, `approved`, `l2_pending`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "approved" => Some(Self::Approved),
            "l2_pending" => Some(Self::L2Pending),
            _ => None,
        }
    }

    /// Canonical lowercase state string for this filter.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Approved => "approved",
            Self::L2Pending => "l2_pending",
        }
    }
}

/// Bounded, secret-redacted projection of a single Coach Loop lesson.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoachLessonView {
    pub id: String,
    pub title: String,
    pub claim: String,
    pub category: String,
    pub tier: String,
    pub state: String,
    pub nodes: Vec<String>,
    pub note: Option<String>,
}

/// Read-only projection of the local Coach Loop lesson store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoachLessonsSnapshot {
    pub schema_version: u8,
    pub available: bool,
    pub active_count: Option<usize>,
    pub approved_count: Option<usize>,
    pub pending_l2_count: Option<usize>,
    pub lessons: Vec<CoachLessonView>,
    pub pending_l2: Vec<CoachLessonView>,
}

impl CoachLessonsSnapshot {
    /// Fail-closed snapshot for a missing store: `available: false` and `null` counts
    /// so unavailable data is never coerced to zero.
    #[must_use]
    pub const fn unavailable() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            available: false,
            active_count: None,
            approved_count: None,
            pending_l2_count: None,
            lessons: Vec::new(),
            pending_l2: Vec::new(),
        }
    }
}

/// Validate the optional query string for `GET`/`HEAD /v1/coach/lessons`.
///
/// Accepts absent/empty query or a single `state=active|approved|l2_pending`.
pub fn parse_query(query: Option<&str>) -> Result<Option<LessonStateFilter>, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(None);
    }
    let mut state = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != "state" {
            return Err("unknown_query_parameter");
        }
        let parsed = LessonStateFilter::parse(value).ok_or("invalid_state")?;
        if state.replace(parsed).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(state)
}

/// Handle `GET` or `HEAD /v1/coach/lessons` after bearer auth and method preflight.
pub(crate) fn respond(
    head: &Head<'_>,
    rw: Option<(&Path, &Path)>,
    fw_dir: Option<&Path>,
    explicit_path: Option<&Path>,
) -> Response {
    let filter = match parse_query(head.query) {
        Ok(filter) => filter,
        Err(code) => return error(400, code),
    };
    let result = if let Some(path) = explicit_path {
        load_snapshot_from_path(path, filter)
    } else if let Some((daemon_dir, skill_dir)) = rw {
        load_snapshot_for_dirs_with_fw(daemon_dir, skill_dir, fw_dir, filter)
    } else if let Some(fw) = fw_dir {
        load_sqlite_snapshot_in_dir(fw, filter)
            .map(|opt| opt.unwrap_or_else(CoachLessonsSnapshot::unavailable))
    } else {
        return error(503, "coach_lessons_unavailable");
    };
    match result {
        Ok(snapshot) => {
            let value = serde_json::to_value(&snapshot).expect("serializable coach lessons snapshot");
            json_response(200, &value)
        }
        Err(_) => error(503, "coach_lessons_unavailable"),
    }
}

/// Request payload for `POST /v1/coach/lessons/propose`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeLessonRequest {
    pub proposer: String,
    pub claim: String,
    pub category: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default, alias = "node_ids")]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub expected_seq: Option<u64>,
}

/// Request payload for `POST /v1/coach/lessons/verify`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyLessonRequest {
    pub lesson_id: String,
    pub verifier: String,
    pub supported: bool,
    #[serde(default)]
    pub activate: Option<bool>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Response payload for `POST /v1/coach/lessons/propose`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposeLessonResponse {
    pub schema_version: u8,
    pub seq: u64,
    pub lesson: CoachLessonView,
    pub proposer: String,
}

/// Response payload for `POST /v1/coach/lessons/verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyLessonResponse {
    pub schema_version: u8,
    pub lesson: CoachLessonView,
    pub verifier: String,
}

/// Structured error for Coach lesson write endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoachWriteError {
    InvalidInput(&'static str),
    PinnedVerifierRequired,
    SelfVerificationForbidden,
    NotFound,
    DuplicateLesson,
    SeqConflict,
    InvalidStateTransition,
    StoreLimitReached,
    UnsupportedStoreFormat,
    Unavailable,
}

impl CoachWriteError {
    fn into_response(self) -> Response {
        match self {
            Self::InvalidInput(code) => error(400, code),
            Self::PinnedVerifierRequired => {
                let payload = serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "error": {
                        "code": "pinned_verifier_required",
                        "message": "lesson verification requires a pinned MCP server identity (use fw-mcp lesson_verify)",
                    }
                });
                json_response(403, &payload)
            }
            Self::SelfVerificationForbidden => error(403, "self_verification_forbidden"),
            Self::NotFound => error(404, "lesson_not_found"),
            Self::DuplicateLesson => error(409, "duplicate_lesson"),
            Self::SeqConflict => error(409, "seq_conflict"),
            Self::InvalidStateTransition => error(409, "invalid_state_transition"),
            Self::StoreLimitReached => error(409, "coach_lessons_store_full"),
            Self::UnsupportedStoreFormat => error(409, "unsupported_store_format"),
            Self::Unavailable => error(503, "coach_lessons_unavailable"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct StoredLessonRecord {
    id: String,
    title: String,
    claim: String,
    category: String,
    tier: String,
    state: String,
    nodes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    op: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

struct StoredLessonStore {
    top_level: Map<String, Value>,
    records: Vec<StoredLessonRecord>,
    pending_l2_ids: HashSet<String>,
    seq: u64,
    audit_log: Vec<Value>,
}

impl StoredLessonRecord {
    fn to_view(&self) -> CoachLessonView {
        CoachLessonView {
            id: self.id.clone(),
            title: self.title.clone(),
            claim: self.claim.clone(),
            category: self.category.clone(),
            tier: self.tier.clone(),
            state: self.state.clone(),
            nodes: self.nodes.clone(),
            note: self.note.clone(),
        }
    }
}

/// Handle `POST /v1/coach/lessons/propose` after bearer auth and method preflight.
pub(crate) fn respond_propose(
    head: &Head<'_>,
    rw: Option<(&Path, &Path)>,
    fw_dir: Option<&Path>,
    explicit_path: Option<&Path>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let req: ProposeLessonRequest = match parse_write_body(head.body) {
        Ok(req) => req,
        Err(err) => return err.into_response(),
    };
    let path = match resolve_write_store_path(rw, fw_dir, explicit_path) {
        Ok(path) => path,
        Err(err) => return err.into_response(),
    };
    match propose_lesson_in_path(&path, &req) {
        Ok(resp) => {
            let value = serde_json::to_value(&resp).expect("serializable propose lesson response");
            json_response(201, &value)
        }
        Err(err) => err.into_response(),
    }
}

/// Handle `POST /v1/coach/lessons/verify` after bearer auth and method preflight.
///
/// Loopback HTTP uses a single shared daemon bearer token with no per-seat caller-bound
/// principal, so caller-supplied `verifier` identities cannot be trusted over HTTP.
/// Always fails closed with `403 pinned_verifier_required`.
pub(crate) fn respond_verify(
    _head: &Head<'_>,
    _rw: Option<(&Path, &Path)>,
    _fw_dir: Option<&Path>,
    _explicit_path: Option<&Path>,
) -> Response {
    CoachWriteError::PinnedVerifierRequired.into_response()
}

/// Propose a new Coach Loop lesson and persist it atomically to `path`.
pub fn propose_lesson_in_path(
    path: &Path,
    req: &ProposeLessonRequest,
) -> Result<ProposeLessonResponse, CoachWriteError> {
    let proposer = validate_actor(&req.proposer, "invalid_proposer")?;
    let claim = sanitize_multiline(&req.claim, MAX_CLAIM_CHARS);
    if claim.is_empty() {
        return Err(CoachWriteError::InvalidInput("invalid_claim"));
    }
    let category = sanitize_single_line(&req.category, MAX_CATEGORY_CHARS);
    if category.is_empty() {
        return Err(CoachWriteError::InvalidInput("invalid_category"));
    }
    let op = match req.op.as_deref() {
        None => DEFAULT_LESSON_OP.to_owned(),
        Some(raw) => {
            let cleaned = sanitize_single_line(raw, MAX_OP_CHARS);
            if !VALID_ADDITIVE_OPS.contains(&cleaned.as_str()) {
                return Err(CoachWriteError::InvalidInput("invalid_op"));
            }
            cleaned
        }
    };
    let title = match req
        .title
        .as_deref()
        .map(|s| sanitize_single_line(s, MAX_TITLE_CHARS))
        .filter(|s| !s.is_empty())
    {
        Some(t) => t,
        None => derive_title_from_claim(&claim),
    };
    let mut nodes = Vec::with_capacity(req.nodes.len().min(MAX_NODES));
    for raw_node in req.nodes.iter().take(MAX_NODES) {
        let cleaned = sanitize_single_line(raw_node, MAX_NODE_CHARS);
        if !cleaned.is_empty() {
            nodes.push(cleaned);
        }
    }
    let note = req.note.as_deref().and_then(non_empty_note);

    mutate_json_store(path, |store| {
        if let Some(expected) = req.expected_seq
            && store.seq != expected
        {
            return Err(CoachWriteError::SeqConflict);
        }
        if store.records.len() >= MAX_STORED_LESSONS {
            return Err(CoachWriteError::StoreLimitReached);
        }
        let dedup_claim = normalize_dedup_key(&claim);
        let dedup_cat = category.to_ascii_lowercase();
        let is_dup = store.records.iter().any(|existing| {
            !matches!(existing.state.as_str(), "rejected" | "retired" | "rolled_back")
                && existing.category.to_ascii_lowercase() == dedup_cat
                && normalize_dedup_key(&existing.claim) == dedup_claim
        });
        if is_dup {
            return Err(CoachWriteError::DuplicateLesson);
        }

        let next_seq = store
            .seq
            .checked_add(1)
            .ok_or(CoachWriteError::StoreLimitReached)?;
        let id = next_lesson_id(&store.records, &store.pending_l2_ids);
        let record = StoredLessonRecord {
            id,
            title,
            claim,
            category,
            tier: default_tier_for_state("proposed"),
            state: "proposed".to_owned(),
            nodes,
            note,
            proposer: Some(proposer.clone()),
            verifier: None,
            op: Some(op),
            extra: Map::new(),
        };
        let view = record.to_view();
        let audit_entry = serde_json::json!({
            "seq": next_seq,
            "ts": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "op": "propose",
            "id": &view.id,
            "proposer": &proposer,
        });
        store.seq = next_seq;
        if store.audit_log.len() >= MAX_AUDIT_LOG_ENTRIES {
            let excess = store.audit_log.len() + 1 - MAX_AUDIT_LOG_ENTRIES;
            store.audit_log.drain(..excess);
        }
        store.audit_log.push(audit_entry);
        store.records.push(record);
        Ok(ProposeLessonResponse {
            schema_version: SCHEMA_VERSION,
            seq: next_seq,
            lesson: view,
            proposer,
        })
    })
}

/// Verify a proposed Coach Loop lesson and persist the state transition atomically to `path`.
pub fn verify_lesson_in_path(
    path: &Path,
    req: &VerifyLessonRequest,
) -> Result<VerifyLessonResponse, CoachWriteError> {
    let lesson_id =
        validate_id(&req.lesson_id).map_err(|_| CoachWriteError::InvalidInput("invalid_lesson_id"))?;
    let verifier = validate_actor(&req.verifier, "invalid_verifier")?;
    let requested_tier = match req.tier.as_deref() {
        None => None,
        Some(raw) => {
            let cleaned = sanitize_single_line(raw, MAX_TIER_CHARS);
            if cleaned != "L3" {
                return Err(CoachWriteError::InvalidInput("invalid_tier"));
            }
            Some(cleaned)
        }
    };
    let note = req.note.as_deref().and_then(non_empty_note);
    let activate = req.activate.unwrap_or(false);

    mutate_json_store(path, |store| {
        let Some(record) = store.records.iter_mut().find(|r| r.id == lesson_id) else {
            return Err(CoachWriteError::NotFound);
        };
        if record.state != "proposed" {
            return Err(CoachWriteError::InvalidStateTransition);
        }
        let Some(proposer) = record.proposer.as_deref().filter(|p| !p.is_empty()) else {
            return Err(CoachWriteError::InvalidStateTransition);
        };
        if proposer.eq_ignore_ascii_case(&verifier) {
            return Err(CoachWriteError::SelfVerificationForbidden);
        }
        if req.supported {
            if activate {
                record.state = "active".to_owned();
                record.tier = requested_tier.unwrap_or_else(|| "L3".to_owned());
            } else {
                record.state = "verified".to_owned();
                if let Some(tier) = requested_tier {
                    record.tier = tier;
                }
            }
        } else {
            record.state = "rejected".to_owned();
        }
        if let Some(n) = note {
            record.note = Some(n);
        }
        record.verifier = Some(verifier.clone());
        Ok(VerifyLessonResponse {
            schema_version: SCHEMA_VERSION,
            lesson: record.to_view(),
            verifier,
        })
    })
}

fn parse_write_body<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, CoachWriteError> {
    if body.is_empty() || body.len() > MAX_COACH_WRITE_BODY_BYTES {
        return Err(CoachWriteError::InvalidInput("invalid_json"));
    }
    let limits = Limits {
        max_bytes: MAX_COACH_WRITE_BODY_BYTES,
        ..Limits::default()
    };
    let val = parse_strict(body, limits).map_err(|_| CoachWriteError::InvalidInput("invalid_json"))?;
    serde_json::from_value(val).map_err(|_| CoachWriteError::InvalidInput("invalid_payload"))
}

fn resolve_write_store_path(
    rw: Option<(&Path, &Path)>,
    fw_dir: Option<&Path>,
    explicit_path: Option<&Path>,
) -> Result<PathBuf, CoachWriteError> {
    if let Some(path) = explicit_path {
        ensure_writable_json_path(path)?;
        return Ok(path.to_path_buf());
    }
    let Some((daemon_dir, skill_dir)) = rw else {
        if let Some(fw) = fw_dir
            && sqlite_store_exists_in_dir(fw).map_err(|_| CoachWriteError::Unavailable)?
        {
            return Err(CoachWriteError::UnsupportedStoreFormat);
        }
        return Err(CoachWriteError::Unavailable);
    };
    verify_dir_no_reparse(skill_dir).map_err(|_| CoachWriteError::Unavailable)?;
    if let Some(configured) =
        configured_snapshot_path(skill_dir).map_err(|_| CoachWriteError::Unavailable)?
    {
        ensure_writable_json_path(&configured)?;
        return Ok(configured);
    }
    verify_dir_no_reparse(daemon_dir).map_err(|_| CoachWriteError::Unavailable)?;
    for dir in [daemon_dir, skill_dir] {
        for name in DEFAULT_SNAPSHOT_FILES {
            let candidate = dir.join(name);
            if regular_exists_no_follow(&candidate).map_err(|_| CoachWriteError::Unavailable)? {
                ensure_writable_json_path(&candidate)?;
                return Ok(candidate);
            }
        }
    }
    for dir in [skill_dir, daemon_dir] {
        if sqlite_store_exists_in_dir(dir).map_err(|_| CoachWriteError::Unavailable)? {
            return Err(CoachWriteError::UnsupportedStoreFormat);
        }
    }
    if let Some(fw) = fw_dir
        && fw != skill_dir
        && fw != daemon_dir
        && sqlite_store_exists_in_dir(fw).map_err(|_| CoachWriteError::Unavailable)?
    {
        return Err(CoachWriteError::UnsupportedStoreFormat);
    }
    let default_path = daemon_dir.join(DEFAULT_WRITE_STORE_FILE);
    ensure_writable_json_path(&default_path)?;
    Ok(default_path)
}

fn is_sqlite_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sqlite3"))
}

fn ensure_writable_json_path(path: &Path) -> Result<(), CoachWriteError> {
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
        || is_sqlite_path(path)
    {
        return Err(CoachWriteError::UnsupportedStoreFormat);
    }
    verify_parent_no_reparse(path).map_err(|_| CoachWriteError::Unavailable)?;
    let _ = regular_exists_no_follow(path).map_err(|_| CoachWriteError::Unavailable)?;
    Ok(())
}

fn acquire_store_lock(
    lock_path: &Path,
    wait: Duration,
    poll: Duration,
) -> Result<File, CoachWriteError> {
    let deadline = Instant::now() + wait;
    loop {
        match lock(lock_path) {
            Ok(Some(guard)) => return Ok(guard),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(CoachWriteError::Unavailable);
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(poll.min(remaining));
            }
            Err(_) => return Err(CoachWriteError::Unavailable),
        }
    }
}

fn mutate_json_store<T>(
    path: &Path,
    mutate: impl FnOnce(&mut StoredLessonStore) -> Result<T, CoachWriteError>,
) -> Result<T, CoachWriteError> {
    ensure_writable_json_path(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(CoachWriteError::Unavailable)?;
    let lock_path = parent.join(STORE_LOCK_FILE);
    let _guard = acquire_store_lock(
        &lock_path,
        Duration::from_millis(COACH_LOCK_WAIT_MS),
        Duration::from_millis(COACH_LOCK_POLL_MS),
    )?;

    // Fail closed if creating default `coach-lessons.json` would shadow an active
    // sibling `.jsonl` or sibling/nested `.sqlite3` store.
    if path.file_name() == Some(OsStr::new(DEFAULT_WRITE_STORE_FILE))
        && !regular_exists_no_follow(path).map_err(|_| CoachWriteError::Unavailable)?
        && (regular_exists_no_follow(&parent.join(DEFAULT_JSONL_STORE_FILE))
            .map_err(|_| CoachWriteError::Unavailable)?
            || sqlite_store_exists_in_dir(parent).map_err(|_| CoachWriteError::Unavailable)?)
    {
        return Err(CoachWriteError::UnsupportedStoreFormat);
    }

    let mut store = load_stored_store(path).map_err(|_| CoachWriteError::Unavailable)?;
    let result = mutate(&mut store)?;

    let mut out_map = store.top_level;
    out_map.insert("schema_version".to_owned(), Value::from(SCHEMA_VERSION));
    out_map.insert("available".to_owned(), Value::Bool(true));
    out_map.insert("seq".to_owned(), Value::from(store.seq));
    out_map.insert(
        "lessons".to_owned(),
        serde_json::to_value(&store.records).map_err(|_| CoachWriteError::Unavailable)?,
    );
    if !store.audit_log.is_empty() {
        out_map.insert("audit_log".to_owned(), Value::Array(store.audit_log));
    }
    let payload = Value::Object(out_map);
    let bytes = serde_json::to_vec_pretty(&payload).map_err(|_| CoachWriteError::Unavailable)?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err(CoachWriteError::StoreLimitReached);
    }
    // Re-verify target has not been swapped for a reparse point / symlink under lock.
    let _ = regular_exists_no_follow(path).map_err(|_| CoachWriteError::Unavailable)?;
    atomic(path, &bytes, None).map_err(|_| CoachWriteError::Unavailable)?;
    Ok(result)
}

const KNOWN_RECORD_KEYS: [&str; 11] = [
    "id",
    "title",
    "claim",
    "category",
    "tier",
    "state",
    "nodes",
    "note",
    "proposer",
    "verifier",
    "op",
];

fn load_stored_store(path: &Path) -> io::Result<StoredLessonStore> {
    verify_parent_no_reparse(path)?;
    if !regular_exists_no_follow(path)? {
        return Ok(StoredLessonStore {
            top_level: Map::new(),
            records: Vec::new(),
            pending_l2_ids: HashSet::new(),
            seq: 0,
            audit_log: Vec::new(),
        });
    }
    let bytes = read(path, MAX_STORE_BYTES)?;
    let limits = Limits {
        max_bytes: MAX_STORE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits).map_err(|_| invalid("corrupt coach lessons JSON"))?;
    let (top_level, items, pending_l2_ids, seq, audit_log) = match value {
        Value::Array(arr) => (Map::new(), arr, HashSet::new(), 0, Vec::new()),
        Value::Object(mut map) => {
            if let Some(version) = map.get("schema_version")
                && version.as_u64() != Some(u64::from(SCHEMA_VERSION))
            {
                return Err(invalid("unsupported coach lessons schema_version"));
            }
            if map.contains_key("events") {
                return Err(invalid("cannot mutate read-only events snapshot"));
            }
            let seq = match map.remove("seq") {
                None | Some(Value::Null) => 0,
                Some(v) => v
                    .as_u64()
                    .ok_or_else(|| invalid("coach lessons seq must be a non-negative integer"))?,
            };
            let audit_log = match map.remove("audit_log") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(arr)) => arr,
                Some(_) => return Err(invalid("coach lessons audit_log must be a JSON array")),
            };
            let mut pending_ids = HashSet::new();
            if let Some(pending_val) = map.get("pending_l2") {
                let pending_arr = pending_val
                    .as_array()
                    .ok_or_else(|| invalid("pending_l2 must be a JSON array"))?;
                for pending in parse_lesson_array(pending_arr, Some("l2_pending"))? {
                    pending_ids.insert(pending.id);
                }
            }
            if let Some(avail) = map.get("available") {
                let Some(flag) = avail.as_bool() else {
                    return Err(invalid("coach lessons available must be a boolean"));
                };
                if !flag {
                    if let Some(lessons) = map.get("lessons")
                        && !lessons.as_array().is_some_and(Vec::is_empty)
                    {
                        return Err(invalid("unavailable snapshot must not carry lessons"));
                    }
                    if !pending_ids.is_empty() {
                        return Err(invalid("unavailable snapshot must not carry pending_l2"));
                    }
                    map.remove("lessons");
                    return Ok(StoredLessonStore {
                        top_level: map,
                        records: Vec::new(),
                        pending_l2_ids: pending_ids,
                        seq,
                        audit_log,
                    });
                }
            }
            let lessons_val = map
                .remove("lessons")
                .ok_or_else(|| invalid("coach lessons object must contain a lessons array"))?;
            let Value::Array(arr) = lessons_val else {
                return Err(invalid("coach lessons object must contain a lessons array"));
            };
            (map, arr, pending_ids, seq, audit_log)
        }
        _ => return Err(invalid("coach lessons JSON must be an object or array")),
    };
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in &items {
        let view = parse_lesson_object(item, None)?;
        if !seen.insert(view.id.clone()) {
            return Err(invalid("duplicate lesson id in snapshot"));
        }
        let obj = item
            .as_object()
            .ok_or_else(|| invalid("lesson entry must be object"))?;
        let proposer = match obj.get("proposer") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let cleaned = sanitize_single_line(s, MAX_ACTOR_CHARS);
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            Some(_) => return Err(invalid("lesson proposer must be a string")),
        };
        let verifier = match obj.get("verifier") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let cleaned = sanitize_single_line(s, MAX_ACTOR_CHARS);
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            Some(_) => return Err(invalid("lesson verifier must be a string")),
        };
        let op = match obj.get("op") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let cleaned = sanitize_single_line(s, MAX_OP_CHARS);
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            Some(_) => return Err(invalid("lesson op must be a string")),
        };
        let mut extra = Map::new();
        for (k, v) in obj {
            if !KNOWN_RECORD_KEYS.contains(&k.as_str()) {
                extra.insert(k.clone(), v.clone());
            }
        }
        out.push(StoredLessonRecord {
            id: view.id,
            title: view.title,
            claim: view.claim,
            category: view.category,
            tier: view.tier,
            state: view.state,
            nodes: view.nodes,
            note: view.note,
            proposer,
            verifier,
            op,
            extra,
        });
    }
    Ok(StoredLessonStore {
        top_level,
        records: out,
        pending_l2_ids,
        seq,
        audit_log,
    })
}

fn validate_actor(raw: &str, err_code: &'static str) -> Result<String, CoachWriteError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_ACTOR_CHARS
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoachWriteError::InvalidInput(err_code));
    }
    Ok(trimmed.to_owned())
}

fn normalize_dedup_key(claim: &str) -> String {
    claim
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn next_lesson_id(records: &[StoredLessonRecord], pending_l2_ids: &HashSet<String>) -> String {
    let mut max_num: u64 = 0;
    let mut existing: HashSet<&str> = records.iter().map(|r| r.id.as_str()).collect();
    for id in pending_l2_ids {
        existing.insert(id.as_str());
    }
    for id in &existing {
        if let Some(num_str) = id.strip_prefix('L')
            && let Ok(n) = num_str.parse::<u64>()
        {
            max_num = max_num.max(n);
        }
    }
    let mut candidate = max_num.saturating_add(1);
    loop {
        let id = format!("L{candidate:06}");
        if !existing.contains(id.as_str()) {
            return id;
        }
        candidate = candidate.saturating_add(1);
    }
}

/// Replay a pre-parsed slice of Coach Loop event JSON objects into a
/// [`CoachLessonsSnapshot`].
pub(crate) fn snapshot_from_event_values(
    events: &[Value],
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    Ok(project_snapshot(replay_events(events)?, filter))
}

fn find_sqlite_store_in_dir(base_dir: &Path) -> io::Result<Option<PathBuf>> {
    if base_dir.as_os_str().is_empty()
        || base_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(invalid("invalid coach lessons directory"));
    }
    verify_dir_no_reparse(base_dir)?;
    let lessons_dir = base_dir.join(DEFAULT_SQLITE_SUBDIR);
    verify_dir_no_reparse(&lessons_dir)?;
    let nested_db = lessons_dir.join(DEFAULT_SQLITE_STORE_FILE);
    if regular_exists_no_follow(&nested_db)? {
        return Ok(Some(nested_db));
    }
    let direct_db = base_dir.join(DEFAULT_SQLITE_STORE_FILE);
    if regular_exists_no_follow(&direct_db)? {
        return Ok(Some(direct_db));
    }
    Ok(None)
}

fn sqlite_store_exists_in_dir(base_dir: &Path) -> io::Result<bool> {
    find_sqlite_store_in_dir(base_dir).map(|opt| opt.is_some())
}

/// Read a Coach Loop snapshot from a `lessons/lessons.sqlite3` store under
/// `base_dir`, returning `Ok(None)` when missing and failing closed on redirects
/// or corrupt SQLite/event data.
pub(crate) fn load_sqlite_snapshot_in_dir(
    base_dir: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<Option<CoachLessonsSnapshot>> {
    let Some(db_path) = find_sqlite_store_in_dir(base_dir)? else {
        return Ok(None);
    };
    read_sqlite_snapshot(&db_path, filter).map(Some)
}

fn read_sqlite_snapshot(
    db_path: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    for suffix in ["-wal", "-shm"] {
        let mut sidecar_os = db_path.as_os_str().to_os_string();
        sidecar_os.push(suffix);
        let sidecar = PathBuf::from(sidecar_os);
        let _ = regular_exists_no_follow(&sidecar)?;
    }
    let val = crate::live_routes::run_python_sqlite_ro(
        PYTHON_COACH_SQLITE_SCRIPT,
        &[db_path.as_os_str()],
        COACH_SQLITE_TIMEOUT,
        MAX_COACH_SQLITE_OUTPUT_BYTES,
        12,
    )
    .ok_or_else(|| invalid("unreadable or corrupt coach lessons sqlite store"))?;
    let events = val
        .as_array()
        .ok_or_else(|| invalid("coach lessons sqlite store missing events table"))?;
    snapshot_from_event_values(events, filter)
}

/// Load a read-only [`CoachLessonsSnapshot`] from `path`.
///
/// Returns `Ok(CoachLessonsSnapshot::unavailable())` when `path` does not exist
/// under a clean (non-redirected) parent directory. Fails closed on symlinks,
/// Windows reparse points, non-regular files, oversized files, or corrupt data.
pub fn load_snapshot_from_path(
    path: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    verify_parent_no_reparse(path)?;
    if !regular_exists_no_follow(path)? {
        return Ok(CoachLessonsSnapshot::unavailable());
    }
    if is_sqlite_path(path) {
        return read_sqlite_snapshot(path, filter);
    }
    load_existing_file(path, filter)
}

/// Resolve and load the Coach lessons store from `skill_dir`/`daemon_dir`.
///
/// Checks an optional `coach_lessons.snapshot_path` (or `coach_lessons_path`) in
/// `<skill_dir>/config.json` first, otherwise probes `coach-lessons.json` and
/// `coach-lessons.jsonl` in `daemon_dir` and `skill_dir`, and falls back to
/// `lessons/lessons.sqlite3` when JSON/JSONL files are absent. Any symlink or
/// Windows reparse point along a probed path fails closed with an error.
pub fn load_snapshot_for_dirs(
    daemon_dir: &Path,
    skill_dir: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    load_snapshot_for_dirs_with_fw(daemon_dir, skill_dir, None, filter)
}

fn load_snapshot_for_dirs_with_fw(
    daemon_dir: &Path,
    skill_dir: &Path,
    fw_dir: Option<&Path>,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    verify_dir_no_reparse(skill_dir)?;
    if let Some(configured) = configured_snapshot_path(skill_dir)? {
        return load_snapshot_from_path(&configured, filter);
    }
    verify_dir_no_reparse(daemon_dir)?;
    for dir in [daemon_dir, skill_dir] {
        for name in DEFAULT_SNAPSHOT_FILES {
            let candidate = dir.join(name);
            if regular_exists_no_follow(&candidate)? {
                return load_existing_file(&candidate, filter);
            }
        }
    }
    for dir in [skill_dir, daemon_dir] {
        if let Some(snap) = load_sqlite_snapshot_in_dir(dir, filter)? {
            return Ok(snap);
        }
    }
    if let Some(fw) = fw_dir
        && fw != skill_dir
        && fw != daemon_dir
        && let Some(snap) = load_sqlite_snapshot_in_dir(fw, filter)?
    {
        return Ok(snap);
    }
    Ok(CoachLessonsSnapshot::unavailable())
}

fn configured_snapshot_path(skill_dir: &Path) -> io::Result<Option<PathBuf>> {
    let config_path = skill_dir.join("config.json");
    if !regular_exists_no_follow(&config_path)? {
        return Ok(None);
    }
    let limits = Limits::default();
    let bytes = read(&config_path, limits.max_bytes)?;
    let config = parse_strict(&bytes, limits)
        .map_err(|_| invalid("invalid skill config.json"))?;
    let raw = [
        config
            .get("coach_lessons")
            .and_then(|v| v.get("snapshot_path")),
        config.get("coach_lessons_path"),
        config
            .get("workflow_rules")
            .and_then(|v| v.get("coach"))
            .and_then(|v| v.get("snapshot_path")),
    ]
    .into_iter()
    .flatten()
    .find(|v| !v.is_null());
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Some(path_str) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(invalid("coach_lessons snapshot_path must be a non-empty string"));
    };
    if path_str.contains('\0') {
        return Err(invalid("coach_lessons snapshot_path contains NUL"));
    }
    let path = Path::new(path_str);
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(invalid("coach_lessons snapshot_path must not traverse parent directories"));
    }
    if path.is_absolute() {
        return Ok(Some(path.to_path_buf()));
    }
    if path.has_root()
        || matches!(path.components().next(), Some(Component::Prefix(_)))
    {
        return Err(invalid("coach_lessons snapshot_path must not be drive-relative"));
    }
    Ok(Some(skill_dir.join(path)))
}

enum ParsedStore {
    Unavailable,
    Lessons(Vec<CoachLessonView>),
}

fn load_existing_file(
    path: &Path,
    filter: Option<LessonStateFilter>,
) -> io::Result<CoachLessonsSnapshot> {
    let bytes = read(path, MAX_STORE_BYTES)?;
    let is_jsonl = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"));
    let parsed = if is_jsonl {
        parse_jsonl_store(&bytes)?
    } else {
        parse_json_store(&bytes)?
    };
    Ok(match parsed {
        ParsedStore::Unavailable => CoachLessonsSnapshot::unavailable(),
        ParsedStore::Lessons(lessons) => project_snapshot(lessons, filter),
    })
}

fn parse_json_store(bytes: &[u8]) -> io::Result<ParsedStore> {
    let limits = Limits {
        max_bytes: MAX_STORE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(bytes, limits).map_err(|_| invalid("corrupt coach lessons JSON"))?;
    match value {
        Value::Array(items) => Ok(ParsedStore::Lessons(parse_lesson_array(&items, None)?)),
        Value::Object(map) => parse_json_object_store(&map),
        _ => Err(invalid("coach lessons JSON must be an object or array")),
    }
}

fn parse_json_object_store(map: &Map<String, Value>) -> io::Result<ParsedStore> {
    if let Some(version) = map.get("schema_version")
        && version.as_u64() != Some(u64::from(SCHEMA_VERSION))
    {
        return Err(invalid("unsupported coach lessons schema_version"));
    }
    if let Some(avail) = map.get("available") {
        let Some(flag) = avail.as_bool() else {
            return Err(invalid("coach lessons available must be a boolean"));
        };
        if !flag {
            if let Some(lessons) = map.get("lessons")
                && !lessons.as_array().is_some_and(Vec::is_empty)
            {
                return Err(invalid("unavailable snapshot must not carry lessons"));
            }
            if let Some(pending) = map.get("pending_l2")
                && !pending.as_array().is_some_and(Vec::is_empty)
            {
                return Err(invalid("unavailable snapshot must not carry pending_l2"));
            }
            if map.contains_key("events") {
                return Err(invalid("unavailable snapshot must not carry events"));
            }
            return Ok(ParsedStore::Unavailable);
        }
    }
    if let Some(events_val) = map.get("events") {
        if map.contains_key("lessons") || map.contains_key("pending_l2") {
            return Err(invalid("coach store cannot mix events and lessons arrays"));
        }
        let events = events_val
            .as_array()
            .ok_or_else(|| invalid("events must be a JSON array"))?;
        return Ok(ParsedStore::Lessons(replay_events(events)?));
    }
    let lessons_arr = map
        .get("lessons")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("coach lessons object must contain a lessons array"))?;
    let mut lessons = parse_lesson_array(lessons_arr, None)?;
    if let Some(pending_val) = map.get("pending_l2") {
        let pending_arr = pending_val
            .as_array()
            .ok_or_else(|| invalid("pending_l2 must be a JSON array"))?;
        let pending = parse_lesson_array(pending_arr, Some("l2_pending"))?;
        let mut by_id: HashMap<String, usize> = lessons
            .iter()
            .enumerate()
            .map(|(idx, item)| (item.id.clone(), idx))
            .collect();
        for item in pending {
            if let Some(&idx) = by_id.get(&item.id) {
                if lessons[idx] != item {
                    return Err(invalid("conflicting lesson entry in pending_l2"));
                }
            } else {
                by_id.insert(item.id.clone(), lessons.len());
                lessons.push(item);
            }
        }
    }
    Ok(ParsedStore::Lessons(lessons))
}

fn parse_jsonl_store(bytes: &[u8]) -> io::Result<ParsedStore> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("coach lessons JSONL is not UTF-8"))?;
    let limits = Limits {
        max_bytes: MAX_STORE_BYTES,
        ..Limits::default()
    };
    let mut records = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = parse_strict(trimmed.as_bytes(), limits)
            .map_err(|_| invalid("corrupt coach lessons JSONL line"))?;
        if !val.is_object() {
            return Err(invalid("coach lessons JSONL line must be a JSON object"));
        }
        records.push(val);
    }
    if records.is_empty() {
        return Ok(ParsedStore::Lessons(Vec::new()));
    }
    let is_event = |v: &Value| v.get("kind").is_some() && v.get("lesson_id").is_some();
    let first_is_event = is_event(&records[0]);
    if records.iter().any(|r| is_event(r) != first_is_event) {
        return Err(invalid("coach lessons JSONL mixes event and lesson records"));
    }
    let lessons = if first_is_event {
        replay_events(&records)?
    } else {
        parse_lesson_array(&records, None)?
    };
    Ok(ParsedStore::Lessons(lessons))
}

fn parse_lesson_array(
    items: &[Value],
    expected_state: Option<&str>,
) -> io::Result<Vec<CoachLessonView>> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let view = parse_lesson_object(item, expected_state)?;
        if !seen.insert(view.id.clone()) {
            return Err(invalid("duplicate lesson id in snapshot"));
        }
        out.push(view);
    }
    Ok(out)
}

fn parse_lesson_object(
    value: &Value,
    expected_state: Option<&str>,
) -> io::Result<CoachLessonView> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid("lesson entry must be a JSON object"))?;
    let id = validate_id(
        obj.get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("lesson id must be a string"))?,
    )?;
    let state = match obj.get("state") {
        Some(v) => validate_state(
            v.as_str()
                .ok_or_else(|| invalid("lesson state must be a string"))?,
        )?,
        None => match expected_state {
            Some(s) => s.to_owned(),
            None => return Err(invalid("lesson state is required")),
        },
    };
    if let Some(expected) = expected_state
        && state != expected
    {
        return Err(invalid("lesson state mismatch in pending_l2"));
    }
    let raw_claim = obj
        .get("claim")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("lesson claim must be a string"))?;
    let claim = sanitize_multiline(raw_claim, MAX_CLAIM_CHARS);

    let category = match obj.get("category") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => sanitize_single_line(s, MAX_CATEGORY_CHARS),
        Some(_) => return Err(invalid("lesson category must be a string")),
    };

    let raw_title = match obj.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(sanitize_single_line(s, MAX_TITLE_CHARS)),
        Some(_) => return Err(invalid("lesson title must be a string")),
    };
    let title = match raw_title.filter(|t| !t.is_empty()) {
        Some(t) => t,
        None => derive_title_from_claim(&claim),
    };

    let tier = match (obj.get("tier"), obj.get("level")) {
        (Some(Value::String(s)), _) => sanitize_single_line(s, MAX_TIER_CHARS),
        (Some(Value::Null) | None, Some(Value::String(s))) => sanitize_single_line(s, MAX_TIER_CHARS),
        (Some(Value::Null) | None, Some(Value::Null) | None) => default_tier_for_state(&state),
        _ => return Err(invalid("lesson tier/level must be a string or null")),
    };

    let nodes = parse_nodes_field(obj)?;
    let note = parse_note_field(obj)?;

    Ok(CoachLessonView {
        id,
        title,
        claim,
        category,
        tier,
        state,
        nodes,
        note,
    })
}

fn parse_nodes_field(obj: &Map<String, Value>) -> io::Result<Vec<String>> {
    let val = match (obj.get("nodes"), obj.get("node_ids")) {
        (Some(v), _) if !v.is_null() => v,
        (_, Some(v)) if !v.is_null() => v,
        _ => return Ok(Vec::new()),
    };
    let arr = val
        .as_array()
        .ok_or_else(|| invalid("lesson nodes must be an array"))?;
    let mut out = Vec::with_capacity(arr.len().min(MAX_NODES));
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| invalid("lesson node id must be a string"))?;
        if out.len() < MAX_NODES {
            let cleaned = sanitize_single_line(s, MAX_NODE_CHARS);
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
        }
    }
    Ok(out)
}

fn parse_note_field(obj: &Map<String, Value>) -> io::Result<Option<String>> {
    let direct = match obj.get("note") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(invalid("lesson note must be a string")),
    };
    if let Some(s) = direct {
        return Ok(non_empty_note(s));
    }
    if let Some(verdict) = obj.get("verdict")
        && !verdict.is_null()
    {
        let verdict_obj = verdict
            .as_object()
            .ok_or_else(|| invalid("lesson verdict must be an object"))?;
        match verdict_obj.get("note") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => {
                if let Some(note) = non_empty_note(s) {
                    return Ok(Some(note));
                }
            }
            Some(_) => return Err(invalid("lesson verdict.note must be a string")),
        }
    }
    match obj.get("reason") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => {
            if let Some(note) = non_empty_note(s) {
                return Ok(Some(note));
            }
        }
        Some(_) => return Err(invalid("lesson reason must be a string")),
    }
    match obj.get("reasons") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .ok_or_else(|| invalid("lesson reasons entries must be strings"))?;
                if !s.trim().is_empty() {
                    parts.push(s.trim());
                }
            }
            if parts.is_empty() {
                Ok(None)
            } else {
                Ok(non_empty_note(&parts.join("; ")))
            }
        }
        Some(_) => Err(invalid("lesson reasons must be an array")),
    }
}

struct EventLesson {
    id: String,
    claim: String,
    category: String,
    tier: Option<String>,
    state: String,
    nodes: Vec<String>,
    note: Option<String>,
    events: u64,
}

fn replay_events(events: &[Value]) -> io::Result<Vec<CoachLessonView>> {
    let mut lessons: BTreeMap<String, EventLesson> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut last_event_id: Option<i64> = None;

    for row in events {
        let obj = row
            .as_object()
            .ok_or_else(|| invalid("coach event must be a JSON object"))?;
        if let Some(id_val) = obj.get("id") {
            let eid = id_val
                .as_i64()
                .ok_or_else(|| invalid("coach event id must be an integer"))?;
            if let Some(prev) = last_event_id
                && eid <= prev
            {
                return Err(invalid("coach event ids are not strictly increasing"));
            }
            last_event_id = Some(eid);
        }
        let lid = validate_id(
            obj.get("lesson_id")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("coach event lesson_id must be a string"))?,
        )?;
        let seq = obj
            .get("seq")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("coach event seq must be a non-negative integer"))?;
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("coach event kind must be a string"))?;

        let payload_val = match obj.get("payload") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(Value::String(s)) => parse_strict(
                s.as_bytes(),
                Limits {
                    max_bytes: MAX_STORE_BYTES,
                    ..Limits::default()
                },
            )
            .map_err(|_| invalid("corrupt coach event payload JSON"))?,
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return Err(invalid("coach event payload must be JSON object or string")),
        };
        let payload = payload_val
            .as_object()
            .ok_or_else(|| invalid("coach event payload must be an object"))?;

        let expected_seq = lessons.get(&lid).map_or(1, |l| l.events + 1);
        if seq != expected_seq {
            return Err(invalid("coach lesson event sequence jumped"));
        }

        match kind {
            "proposed" => {
                if lessons.contains_key(&lid) {
                    return Err(invalid("duplicate proposed event for lesson"));
                }
                let raw_claim = payload
                    .get("claim")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("proposed event missing claim"))?;
                let claim = sanitize_multiline(raw_claim, MAX_CLAIM_CHARS);
                let category = match payload.get("category") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => sanitize_single_line(s, MAX_CATEGORY_CHARS),
                    Some(_) => return Err(invalid("proposed event category must be a string")),
                };
                let nodes = parse_nodes_field(payload)?;
                order.push(lid.clone());
                lessons.insert(
                    lid.clone(),
                    EventLesson {
                        id: lid,
                        claim,
                        category,
                        tier: None,
                        state: "proposed".to_owned(),
                        nodes,
                        note: None,
                        events: 1,
                    },
                );
            }
            "verified" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("verified event for unknown lesson"))?;
                if lesson.state != "proposed" {
                    return Err(invalid("illegal transition to verified"));
                }
                lesson.state = "verified".to_owned();
                lesson.events += 1;
                if let Some(note) = parse_note_field(payload)? {
                    lesson.note = Some(note);
                }
            }
            "classified" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("classified event for unknown lesson"))?;
                if lesson.state != "verified" {
                    return Err(invalid("classified event outside verified state"));
                }
                let level = payload
                    .get("level")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("classified event missing level"))?;
                lesson.tier = Some(sanitize_single_line(level, MAX_TIER_CHARS));
                lesson.events += 1;
                if lesson.note.is_none()
                    && let Some(note) = parse_note_field(payload)?
                {
                    lesson.note = Some(note);
                }
            }
            "l2_pending" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("l2_pending event for unknown lesson"))?;
                if lesson.state != "verified" {
                    return Err(invalid("illegal transition to l2_pending"));
                }
                lesson.state = "l2_pending".to_owned();
                lesson.tier = Some("L2".to_owned());
                lesson.events += 1;
                if lesson.note.is_none()
                    && let Some(note) = parse_note_field(payload)?
                {
                    lesson.note = Some(note);
                }
            }
            "approved" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("approved event for unknown lesson"))?;
                if lesson.state != "l2_pending" {
                    return Err(invalid("illegal transition to approved"));
                }
                lesson.state = "approved".to_owned();
                lesson.tier = Some("L2".to_owned());
                lesson.events += 1;
            }
            "active" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("active event for unknown lesson"))?;
                if !matches!(lesson.state.as_str(), "verified" | "approved") {
                    return Err(invalid("illegal transition to active"));
                }
                lesson.state = "active".to_owned();
                lesson.tier = Some("L3".to_owned());
                lesson.events += 1;
            }
            "rejected" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("rejected event for unknown lesson"))?;
                if !matches!(lesson.state.as_str(), "proposed" | "verified" | "l2_pending") {
                    return Err(invalid("illegal transition to rejected"));
                }
                lesson.state = "rejected".to_owned();
                lesson.events += 1;
                if let Some(note) = parse_note_field(payload)? {
                    lesson.note = Some(note);
                }
            }
            "retired" | "rolled_back" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("terminal event for unknown lesson"))?;
                if !matches!(lesson.state.as_str(), "active" | "approved") {
                    return Err(invalid("illegal terminal transition"));
                }
                lesson.state = kind.to_owned();
                lesson.events += 1;
                if let Some(note) = parse_note_field(payload)? {
                    lesson.note = Some(note);
                }
            }
            "hit" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("hit event for unknown lesson"))?;
                if !matches!(lesson.state.as_str(), "active" | "approved") {
                    return Err(invalid("hit event for non-live lesson"));
                }
                lesson.events += 1;
            }
            "shadow_would_activate" => {
                let lesson = lessons
                    .get_mut(&lid)
                    .ok_or_else(|| invalid("shadow event for unknown lesson"))?;
                if lesson.state != "verified" {
                    return Err(invalid("shadow_would_activate outside verified state"));
                }
                lesson.events += 1;
            }
            _ => return Err(invalid("unknown coach lesson event kind")),
        }
    }

    let mut views = Vec::with_capacity(order.len());
    for lid in order {
        if let Some(lesson) = lessons.remove(&lid) {
            let title = derive_title_from_claim(&lesson.claim);
            let tier = lesson
                .tier
                .unwrap_or_else(|| default_tier_for_state(&lesson.state));
            views.push(CoachLessonView {
                id: lesson.id,
                title,
                claim: lesson.claim,
                category: lesson.category,
                tier,
                state: lesson.state,
                nodes: lesson.nodes,
                note: lesson.note,
            });
        }
    }
    Ok(views)
}

fn project_snapshot(
    all_lessons: Vec<CoachLessonView>,
    filter: Option<LessonStateFilter>,
) -> CoachLessonsSnapshot {
    let mut active_count = 0usize;
    let mut approved_count = 0usize;
    let mut pending_l2_count = 0usize;
    let mut pending_l2 = Vec::new();
    let mut filtered = Vec::new();

    for lesson in all_lessons {
        match lesson.state.as_str() {
            "active" => active_count += 1,
            "approved" => approved_count += 1,
            "l2_pending" => {
                pending_l2_count += 1;
                pending_l2.push(lesson.clone());
            }
            _ => {}
        }
        if filter.is_none_or(|f| lesson.state == f.as_str()) {
            filtered.push(lesson);
        }
    }

    CoachLessonsSnapshot {
        schema_version: SCHEMA_VERSION,
        available: true,
        active_count: Some(active_count),
        approved_count: Some(approved_count),
        pending_l2_count: Some(pending_l2_count),
        lessons: cap_tail(filtered),
        pending_l2: cap_tail(pending_l2),
    }
}

fn cap_tail(mut items: Vec<CoachLessonView>) -> Vec<CoachLessonView> {
    if items.len() > MAX_LESSONS {
        let start = items.len() - MAX_LESSONS;
        items.drain(..start);
    }
    items
}

fn validate_id(raw: &str) -> io::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_ID_CHARS
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(invalid("invalid lesson id"));
    }
    Ok(trimmed.to_owned())
}

fn validate_state(raw: &str) -> io::Result<String> {
    let trimmed = raw.trim();
    if !VALID_STATES.contains(&trimmed) {
        return Err(invalid("invalid coach lesson state"));
    }
    Ok(trimmed.to_owned())
}

fn default_tier_for_state(state: &str) -> String {
    match state {
        "active" => "L3".to_owned(),
        "approved" | "l2_pending" => "L2".to_owned(),
        _ => "unknown".to_owned(),
    }
}

fn non_empty_note(raw: &str) -> Option<String> {
    let cleaned = sanitize_multiline(raw, MAX_NOTE_CHARS);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let redacted = redact_text(raw);
    let collapsed = redacted
        .chars()
        .map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c })
        .collect::<String>();
    let normalized = collapsed.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&normalized, max_chars)
}

fn sanitize_multiline(raw: &str, max_chars: usize) -> String {
    let redacted = redact_text(raw);
    let cleaned: String = redacted
        .chars()
        .map(|c| {
            if c == '\n' || c == '\t' {
                c
            } else if c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    truncate_chars(cleaned.trim(), max_chars)
}

fn derive_title_from_claim(claim: &str) -> String {
    let first_line = claim.lines().find(|l| !l.trim().is_empty()).unwrap_or(claim);
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, DEFAULT_DERIVED_TITLE_CHARS)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let mut prefix: String = text.chars().take(max_chars - 3).collect();
    while prefix.ends_with(char::is_whitespace) {
        prefix.pop();
    }
    prefix.push_str("...");
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::{RedirectGuard, temp_root};
    use serde_json::json;
    use std::fs;

    #[test]
    fn missing_store_returns_unavailable_with_null_counts_never_fake_zeros() {
        let root = temp_root("fw-coach-missing");
        let daemon = root.join("daemon");
        let skill = root.join("skill");
        fs::create_dir_all(&daemon).unwrap();
        fs::create_dir_all(&skill).unwrap();

        let snap = load_snapshot_for_dirs(&daemon, &skill, None).unwrap();
        assert_eq!(snap, CoachLessonsSnapshot::unavailable());
        assert!(!snap.available);
        assert_eq!(snap.active_count, None);
        assert_eq!(snap.approved_count, None);
        assert_eq!(snap.pending_l2_count, None);
        assert!(snap.lessons.is_empty());
        assert!(snap.pending_l2.is_empty());

        let val = serde_json::to_value(&snap).unwrap();
        assert_eq!(val["schema_version"], 1);
        assert_eq!(val["available"], false);
        assert!(val["active_count"].is_null());
        assert!(val["approved_count"].is_null());
        assert!(val["pending_l2_count"].is_null());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn projects_active_approved_l2_pending_filters_and_redacts_secrets() {
        let root = temp_root("fw-coach-project");
        let path = root.join("coach-lessons.json");
        let long_claim = "a".repeat(MAX_CLAIM_CHARS + 100);
        let long_note = "n".repeat(MAX_NOTE_CHARS + 80);
        let payload = json!({
            "lessons": [
                {
                    "id": "L000001",
                    "title": "Run clippy before PR",
                    "claim": "Always run cargo clippy with sk-ant-secret1234567890abcdef and https://alice:hunter2@example.com/hook",
                    "category": "engineering",
                    "level": "L3",
                    "state": "active",
                    "node_ids": ["gate-core", "review"],
                    "verdict": { "note": "Verified on Bearer my_super_secret_token_xyz" }
                },
                {
                    "id": "L000002",
                    "claim": long_claim,
                    "category": "review",
                    "tier": "L2",
                    "state": "approved",
                    "nodes": ["pr-review"],
                    "note": long_note
                },
                {
                    "id": "L000003",
                    "claim": "Owner review needed for api_key=topsecretvalue123",
                    "category": "tool-op",
                    "state": "l2_pending",
                    "node_ids": ["l2-approval"],
                    "reasons": ["protected target node", "manual check"]
                },
                {
                    "id": "L000004",
                    "claim": "Proposed item waiting on verification",
                    "category": "test-hygiene",
                    "state": "proposed",
                    "node_ids": ["unit-tests"]
                }
            ]
        });
        fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();

        let all = load_snapshot_from_path(&path, None).unwrap();
        assert!(all.available);
        assert_eq!(all.active_count, Some(1));
        assert_eq!(all.approved_count, Some(1));
        assert_eq!(all.pending_l2_count, Some(1));
        assert_eq!(all.lessons.len(), 4);
        assert_eq!(all.pending_l2.len(), 1);
        assert_eq!(all.pending_l2[0].id, "L000003");
        assert_eq!(all.pending_l2[0].tier, "L2");
        assert!(all.pending_l2[0].claim.contains("<redacted>"));
        assert!(!all.pending_l2[0].claim.contains("topsecretvalue123"));
        assert_eq!(
            all.pending_l2[0].note.as_deref(),
            Some("protected target node; manual check")
        );

        // Secret redaction on L000001 claim and note.
        let l1 = &all.lessons[0];
        assert!(!l1.claim.contains("sk-ant-secret1234567890abcdef"));
        assert!(!l1.claim.contains("hunter2"));
        assert!(l1.claim.contains("<redacted>"));
        let l1_note = l1.note.as_deref().unwrap();
        assert!(!l1_note.contains("my_super_secret_token_xyz"));
        assert!(l1_note.contains("<redacted>"));

        // Bounds on claim and note on L000002.
        let l2 = &all.lessons[1];
        assert_eq!(l2.claim.chars().count(), MAX_CLAIM_CHARS);
        assert!(l2.claim.ends_with("..."));
        assert_eq!(l2.note.as_deref().unwrap().chars().count(), MAX_NOTE_CHARS);
        assert!(l2.note.as_deref().unwrap().ends_with("..."));

        // State filters keep store counts intact while filtering `lessons`.
        let active_only = load_snapshot_from_path(&path, Some(LessonStateFilter::Active)).unwrap();
        assert_eq!(active_only.active_count, Some(1));
        assert_eq!(active_only.approved_count, Some(1));
        assert_eq!(active_only.pending_l2_count, Some(1));
        assert_eq!(active_only.lessons.len(), 1);
        assert_eq!(active_only.lessons[0].id, "L000001");

        let approved_only =
            load_snapshot_from_path(&path, Some(LessonStateFilter::Approved)).unwrap();
        assert_eq!(approved_only.lessons.len(), 1);
        assert_eq!(approved_only.lessons[0].id, "L000002");

        let pending_only =
            load_snapshot_from_path(&path, Some(LessonStateFilter::L2Pending)).unwrap();
        assert_eq!(pending_only.lessons.len(), 1);
        assert_eq!(pending_only.lessons[0].id, "L000003");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn jsonl_event_log_replay_and_lesson_cap_work_fail_closed() {
        let root = temp_root("fw-coach-jsonl");
        let path = root.join("coach-lessons.jsonl");
        let mut lines = vec![
            json!({"id": 1, "lesson_id": "L000001", "seq": 1, "kind": "proposed", "actor": "N", "payload": {"claim": "First claim", "category": "engineering", "node_ids": ["n1"]}}).to_string(),
            json!({"id": 2, "lesson_id": "L000001", "seq": 2, "kind": "verified", "actor": "M", "payload": {"verdict": {"note": "Looks good"}}}).to_string(),
            json!({"id": 3, "lesson_id": "L000001", "seq": 3, "kind": "classified", "actor": "coach", "payload": {"level": "L3", "reasons": []}}).to_string(),
            json!({"id": 4, "lesson_id": "L000001", "seq": 4, "kind": "active", "actor": "coach", "payload": {"pruned": []}}).to_string(),
            json!({"id": 5, "lesson_id": "L000002", "seq": 1, "kind": "proposed", "actor": "N", "payload": {"claim": "Legacy L2 claim", "category": "review", "node_ids": ["owner"]}}).to_string(),
            json!({"id": 6, "lesson_id": "L000002", "seq": 2, "kind": "verified", "actor": "M", "payload": {"verdict": {"note": "Needs owner"}}}).to_string(),
            json!({"id": 7, "lesson_id": "L000002", "seq": 3, "kind": "l2_pending", "actor": "coach", "payload": {"reasons": ["protected node"]}}).to_string(),
        ];
        fs::write(&path, lines.join("\n")).unwrap();

        let snap = load_snapshot_from_path(&path, None).unwrap();
        assert!(snap.available);
        assert_eq!(snap.active_count, Some(1));
        assert_eq!(snap.approved_count, Some(0));
        assert_eq!(snap.pending_l2_count, Some(1));
        assert_eq!(snap.lessons.len(), 2);
        assert_eq!(snap.lessons[0].state, "active");
        assert_eq!(snap.lessons[0].tier, "L3");
        assert_eq!(snap.lessons[0].note.as_deref(), Some("Looks good"));
        assert_eq!(snap.pending_l2.len(), 1);
        assert_eq!(snap.pending_l2[0].id, "L000002");

        // Corrupt transition fails closed.
        lines.push(
            json!({"id": 8, "lesson_id": "L000002", "seq": 4, "kind": "active", "actor": "coach", "payload": {"pruned": []}}).to_string(),
        );
        fs::write(&path, lines.join("\n")).unwrap();
        assert!(load_snapshot_from_path(&path, None).is_err());

        // Cap enforcement at MAX_LESSONS (200) keeps newest 200 while reporting full counts.
        let capped_path = root.join("capped.json");
        let many: Vec<Value> = (1..=205)
            .map(|i| {
                json!({
                    "id": format!("L{i:06}"),
                    "claim": format!("Lesson claim {i}"),
                    "category": "engineering",
                    "state": "active",
                    "nodes": ["n1"]
                })
            })
            .collect();
        fs::write(&capped_path, serde_json::to_vec(&many).unwrap()).unwrap();
        let capped = load_snapshot_from_path(&capped_path, None).unwrap();
        assert_eq!(capped.active_count, Some(205));
        assert_eq!(capped.lessons.len(), MAX_LESSONS);
        assert_eq!(capped.lessons.first().unwrap().id, "L000006");
        assert_eq!(capped.lessons.last().unwrap().id, "L000205");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_and_reparse_paths_fail_closed() {
        let root = temp_root("fw-coach-fail-closed");
        let daemon = root.join("daemon");
        let skill = root.join("skill");
        fs::create_dir_all(&daemon).unwrap();
        fs::create_dir_all(&skill).unwrap();

        // Corrupt JSON fails closed.
        let json_path = daemon.join("coach-lessons.json");
        fs::write(&json_path, b"{not valid json").unwrap();
        assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());

        // Unknown state fails closed.
        fs::write(
            &json_path,
            br#"{"lessons":[{"id":"L1","claim":"c","state":"bogus"}]}"#,
        )
        .unwrap();
        assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());
        fs::remove_file(&json_path).unwrap();

        // Reparse point / directory in place of store file fails closed.
        let target = root.join("target-dir");
        fs::create_dir_all(&target).unwrap();
        let redirect = RedirectGuard::new(daemon.join("coach-lessons.json"), &target);
        assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());
        drop(redirect);

        // Redirected daemon directory fails closed.
        let link_daemon = root.join("link-daemon");
        let dir_redirect = RedirectGuard::new(link_daemon.clone(), &target);
        assert!(load_snapshot_for_dirs(&link_daemon, &skill, None).is_err());
        drop(dir_redirect);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn query_parser_rejects_invalid_and_duplicate_parameters() {
        assert_eq!(parse_query(None), Ok(None));
        assert_eq!(parse_query(Some("")), Ok(None));
        assert_eq!(
            parse_query(Some("state=active")),
            Ok(Some(LessonStateFilter::Active))
        );
        assert_eq!(
            parse_query(Some("state=approved")),
            Ok(Some(LessonStateFilter::Approved))
        );
        assert_eq!(
            parse_query(Some("state=l2_pending")),
            Ok(Some(LessonStateFilter::L2Pending))
        );
        assert_eq!(parse_query(Some("state=proposed")), Err("invalid_state"));
        assert_eq!(parse_query(Some("state=")), Err("invalid_state"));
        assert_eq!(
            parse_query(Some("other=active")),
            Err("unknown_query_parameter")
        );
        assert_eq!(
            parse_query(Some("state=active&state=approved")),
            Err("duplicate_query_parameter")
        );
        assert_eq!(parse_query(Some("state")), Err("invalid_query"));
    }

    #[test]
    fn http_loopback_enforces_auth_methods_filters_missing_corrupt_and_reparse() {
        use crate::http::{
            BearerToken, LoopbackServer, Snapshot, route_with_auth, route_with_coach_lessons,
        };
        use chrono::Utc;
        use std::{
            io::{Read, Write},
            net::TcpStream,
            time::{Duration, Instant},
        };

        let secret = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(secret).unwrap();
        let wrong_secret = "fedcba9876543210fedcba9876543210";
        let status_val = json!({});
        let snap = Snapshot {
            status: &status_val,
            providers: &status_val,
        };

        // Auth checks precede method, query, body, and unconfigured checks.
        for raw in [
            "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_owned(),
            "POST /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_owned(),
            "GET /v1/coach/lessons?state=bogus HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_owned(),
            "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 5\r\n\r\nhello"
                .to_owned(),
            format!(
                "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {wrong_secret}\r\n\r\n"
            ),
        ] {
            let resp = route_with_auth(raw.as_bytes(), &snap, Some(&token));
            assert_eq!(resp.status, 401, "expected 401 for {raw:?}");
            assert_eq!(resp.header("www-authenticate"), Some("Bearer"));
            let no_tok = route_with_auth(raw.as_bytes(), &snap, None);
            assert_eq!(no_tok.status, 401);
        }

        // Unconfigured store fails closed with 503.
        let unconf = route_with_auth(
            format!(
                "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .as_bytes(),
            &snap,
            Some(&token),
        );
        assert_eq!(unconf.status, 503);

        // Method 405 and query 400 checks on pure router.
        let post_auth = route_with_coach_lessons(
            format!(
                "POST /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .as_bytes(),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(post_auth.status, 405);
        assert_eq!(post_auth.header("allow"), Some("GET, HEAD"));

        let bad_query = route_with_coach_lessons(
            format!(
                "GET /v1/coach/lessons?state=bogus HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .as_bytes(),
            &snap,
            None,
            Some(&token),
            Utc::now(),
        );
        assert_eq!(bad_query.status, 400);

        // Real TCP loopback server with rw_options.
        let root = temp_root("fw-coach-http");
        let daemon = root.join("daemon");
        let skill = root.join("skill");
        fs::create_dir_all(&daemon).unwrap();
        fs::create_dir_all(&skill).unwrap();

        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_rw_options(daemon.clone(), skill);

        let exchange = |request: Vec<u8>| -> String {
            let addr = server.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&request).unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let until = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < until {
                server.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            String::from_utf8(client.join().unwrap()).unwrap()
        };

        let auth_get = |path_and_query: &str| {
            format!(
                "GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .into_bytes()
        };

        // 1) Missing store -> 200 with available: false and null counts (never fake zeros).
        let missing_resp = exchange(auth_get("/v1/coach/lessons"));
        assert!(missing_resp.starts_with("HTTP/1.1 200"));
        let (_, missing_body) = missing_resp.split_once("\r\n\r\n").unwrap();
        let missing_json: Value = serde_json::from_str(missing_body).unwrap();
        assert_eq!(missing_json["schema_version"], 1);
        assert_eq!(missing_json["available"], false);
        assert!(missing_json["active_count"].is_null());
        assert!(missing_json["approved_count"].is_null());
        assert!(missing_json["pending_l2_count"].is_null());
        assert_eq!(missing_json["lessons"], json!([]));
        assert_eq!(missing_json["pending_l2"], json!([]));

        // 2) Populated store -> GET & HEAD & ?state= filter & secret redaction.
        let store_path = daemon.join("coach-lessons.json");
        let seed = json!({
            "lessons": [
                {
                    "id": "L000010",
                    "title": "Check gate status",
                    "claim": "Never leak sk-ant-secretvalue1234567890 in logs",
                    "category": "engineering",
                    "tier": "L3",
                    "state": "active",
                    "nodes": ["gate-core"],
                    "note": "Approved automatically"
                },
                {
                    "id": "L000011",
                    "claim": "Legacy approved lesson",
                    "category": "review",
                    "tier": "L2",
                    "state": "approved",
                    "nodes": ["review"]
                },
                {
                    "id": "L000012",
                    "claim": "Pending owner decision",
                    "category": "tool-op",
                    "tier": "L2",
                    "state": "l2_pending",
                    "nodes": ["owner"],
                    "note": "Requires owner sign-off"
                }
            ]
        });
        fs::write(&store_path, serde_json::to_vec(&seed).unwrap()).unwrap();

        let ok_resp = exchange(auth_get("/v1/coach/lessons"));
        assert!(ok_resp.starts_with("HTTP/1.1 200"));
        assert!(!ok_resp.contains("sk-ant-secretvalue1234567890"));
        let (_, ok_body) = ok_resp.split_once("\r\n\r\n").unwrap();
        let ok_json: Value = serde_json::from_str(ok_body).unwrap();
        assert_eq!(ok_json["available"], true);
        assert_eq!(ok_json["active_count"], 1);
        assert_eq!(ok_json["approved_count"], 1);
        assert_eq!(ok_json["pending_l2_count"], 1);
        assert_eq!(ok_json["lessons"].as_array().unwrap().len(), 3);
        assert_eq!(ok_json["pending_l2"].as_array().unwrap().len(), 1);
        assert_eq!(ok_json["pending_l2"][0]["id"], "L000012");

        // HEAD matches GET Content-Length with empty body.
        let head_req = format!(
            "HEAD /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
        )
        .into_bytes();
        let head_resp = exchange(head_req);
        assert!(head_resp.starts_with("HTTP/1.1 200"));
        let (head_headers, head_body) = head_resp.split_once("\r\n\r\n").unwrap();
        assert!(head_body.is_empty());
        assert!(head_headers.contains(&format!("Content-Length: {}", ok_body.len())));

        // ?state=l2_pending filter.
        let filtered_resp = exchange(auth_get("/v1/coach/lessons?state=l2_pending"));
        assert!(filtered_resp.starts_with("HTTP/1.1 200"));
        let (_, filtered_body) = filtered_resp.split_once("\r\n\r\n").unwrap();
        let filtered_json: Value = serde_json::from_str(filtered_body).unwrap();
        assert_eq!(filtered_json["lessons"].as_array().unwrap().len(), 1);
        assert_eq!(filtered_json["lessons"][0]["id"], "L000012");
        assert_eq!(filtered_json["active_count"], 1);

        // 3) Corrupt store fails closed with 503.
        fs::write(&store_path, b"corrupt-not-json").unwrap();
        let corrupt_resp = exchange(auth_get("/v1/coach/lessons"));
        assert!(corrupt_resp.starts_with("HTTP/1.1 503"));
        assert!(corrupt_resp.contains("\"code\":\"coach_lessons_unavailable\""));
        fs::remove_file(&store_path).unwrap();

        // 4) Reparse point in place of store file fails closed with 503.
        let target = root.join("redirect-target");
        fs::create_dir_all(&target).unwrap();
        let redirect = RedirectGuard::new(store_path, &target);
        let reparse_resp = exchange(auth_get("/v1/coach/lessons"));
        assert!(reparse_resp.starts_with("HTTP/1.1 503"));
        assert!(reparse_resp.contains("\"code\":\"coach_lessons_unavailable\""));
        drop(redirect);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn propose_and_verify_roundtrip_atomic_redacted_and_cross_actor() {
        let root = temp_root("fw-coach-write-rt");
        let path = root.join("coach-lessons.json");

        // 1) Propose with secrets -> redacted, state = proposed, id = L000001, seq = 1.
        let p1 = propose_lesson_in_path(
            &path,
            &ProposeLessonRequest {
                proposer: "agent_alpha".to_owned(),
                claim: "Run cargo clippy without leaking sk-ant-secret1234567890abcdef".to_owned(),
                category: "engineering".to_owned(),
                title: None,
                op: Some("add_check_step".to_owned()),
                nodes: vec!["gate-core".to_owned(), "review".to_owned()],
                note: Some("From Bearer my_secret_token_xyz".to_owned()),
                expected_seq: Some(0),
            },
        )
        .unwrap();
        assert_eq!(p1.schema_version, SCHEMA_VERSION);
        assert_eq!(p1.seq, 1);
        assert_eq!(p1.lesson.id, "L000001");
        assert_eq!(p1.lesson.state, "proposed");
        assert!(!p1.lesson.claim.contains("sk-ant-secret1234567890abcdef"));
        assert!(p1.lesson.claim.contains("<redacted>"));
        assert!(!p1.lesson.note.as_deref().unwrap().contains("my_secret_token_xyz"));

        // 1b) Mismatched expected_seq rejected with SeqConflict.
        let conflict = propose_lesson_in_path(
            &path,
            &ProposeLessonRequest {
                proposer: "agent_beta".to_owned(),
                claim: "Stale CAS write should fail".to_owned(),
                category: "engineering".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: Some(0),
            },
        );
        assert_eq!(conflict, Err(CoachWriteError::SeqConflict));

        // 2) Duplicate proposal rejected with DuplicateLesson.
        let dup = propose_lesson_in_path(
            &path,
            &ProposeLessonRequest {
                proposer: "agent_beta".to_owned(),
                claim: p1.lesson.claim.clone(),
                category: "ENGINEERING".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: None,
            },
        );
        assert_eq!(dup, Err(CoachWriteError::DuplicateLesson));

        // 3) Self-verification (case-insensitive) forbidden.
        let self_v = verify_lesson_in_path(
            &path,
            &VerifyLessonRequest {
                lesson_id: "L000001".to_owned(),
                verifier: "AGENT_ALPHA".to_owned(),
                supported: true,
                activate: Some(true),
                tier: None,
                note: None,
            },
        );
        assert_eq!(self_v, Err(CoachWriteError::SelfVerificationForbidden));

        // 4) Cross-actor verify with explicit activate=true activates as L3 and redacts verifier note.
        let v1 = verify_lesson_in_path(
            &path,
            &VerifyLessonRequest {
                lesson_id: "L000001".to_owned(),
                verifier: "agent_beta".to_owned(),
                supported: true,
                activate: Some(true),
                tier: Some("L3".to_owned()),
                note: Some("Verified api_key=topsecretvalue999".to_owned()),
            },
        )
        .unwrap();
        assert_eq!(v1.lesson.state, "active");
        assert_eq!(v1.lesson.tier, "L3");
        assert!(!v1.lesson.note.as_deref().unwrap().contains("topsecretvalue999"));
        assert!(v1.lesson.note.as_deref().unwrap().contains("<redacted>"));

        // 5) Re-verifying an active lesson fails closed.
        let rever = verify_lesson_in_path(
            &path,
            &VerifyLessonRequest {
                lesson_id: "L000001".to_owned(),
                verifier: "agent_gamma".to_owned(),
                supported: false,
                activate: None,
                tier: None,
                note: None,
            },
        );
        assert_eq!(rever, Err(CoachWriteError::InvalidStateTransition));

        // 6) Rejected lesson frees dedup key so it can be re-proposed; default activate is false.
        let p2 = propose_lesson_in_path(
            &path,
            &ProposeLessonRequest {
                proposer: "agent_alpha".to_owned(),
                claim: "Pin all new Cargo dependencies".to_owned(),
                category: "engineering".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: Some(1),
            },
        )
        .unwrap();
        assert_eq!(p2.seq, 2);
        assert_eq!(p2.lesson.id, "L000002");
        let v2 = verify_lesson_in_path(
            &path,
            &VerifyLessonRequest {
                lesson_id: "L000002".to_owned(),
                verifier: "agent_beta".to_owned(),
                supported: false,
                activate: None,
                tier: None,
                note: Some("Insufficient evidence".to_owned()),
            },
        )
        .unwrap();
        assert_eq!(v2.lesson.state, "rejected");

        let p3 = propose_lesson_in_path(
            &path,
            &ProposeLessonRequest {
                proposer: "agent_alpha".to_owned(),
                claim: "Pin all new Cargo dependencies".to_owned(),
                category: "engineering".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: Some(2),
            },
        )
        .unwrap();
        assert_eq!(p3.seq, 3);
        assert_eq!(p3.lesson.id, "L000003");

        // Verify with activate omitted (None) defaults to false -> state = "verified", never "active".
        let v3 = verify_lesson_in_path(
            &path,
            &VerifyLessonRequest {
                lesson_id: "L000003".to_owned(),
                verifier: "agent_beta".to_owned(),
                supported: true,
                activate: None,
                tier: None,
                note: None,
            },
        )
        .unwrap();
        assert_eq!(v3.lesson.state, "verified");

        // On-disk store tracks seq and bounded audit_log entries for every propose.
        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["seq"], 3);
        let audit = raw["audit_log"].as_array().unwrap();
        assert_eq!(audit.len(), 3);
        assert_eq!(audit[0]["seq"], 1);
        assert_eq!(audit[0]["op"], "propose");
        assert_eq!(audit[0]["id"], "L000001");
        assert_eq!(audit[0]["proposer"], "agent_alpha");
        assert!(audit[0]["ts"].as_str().is_some_and(|ts| !ts.is_empty()));
        assert_eq!(audit[2]["seq"], 3);
        assert_eq!(audit[2]["id"], "L000003");

        // Snapshot reader reflects all writes cleanly.
        let snap = load_snapshot_from_path(&path, None).unwrap();
        assert!(snap.available);
        assert_eq!(snap.active_count, Some(1));
        assert_eq!(snap.lessons.len(), 3);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn propose_and_verify_fail_closed_on_reparse_and_jsonl() {
        let root = temp_root("fw-coach-write-fc");
        let target = root.join("target-dir");
        fs::create_dir_all(&target).unwrap();

        let redirect_path = root.join("redirected.json");
        let guard = RedirectGuard::new(redirect_path.clone(), &target);
        let err = propose_lesson_in_path(
            &redirect_path,
            &ProposeLessonRequest {
                proposer: "agent_a".to_owned(),
                claim: "Never follow reparse points".to_owned(),
                category: "security".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: None,
            },
        );
        assert_eq!(err, Err(CoachWriteError::Unavailable));
        drop(guard);

        let jsonl_path = root.join("coach-lessons.jsonl");
        let err_jsonl = propose_lesson_in_path(
            &jsonl_path,
            &ProposeLessonRequest {
                proposer: "agent_a".to_owned(),
                claim: "Do not mutate jsonl event logs".to_owned(),
                category: "security".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: None,
            },
        );
        assert_eq!(err_jsonl, Err(CoachWriteError::UnsupportedStoreFormat));

        // Active coach-lessons.jsonl without coach-lessons.json must not be shadowed.
        let daemon_dir = root.join("daemon-jsonl");
        let skill_dir = root.join("skill-jsonl");
        fs::create_dir_all(&daemon_dir).unwrap();
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            daemon_dir.join("coach-lessons.jsonl"),
            "{\"id\":\"L000001\",\"claim\":\"Existing jsonl lesson\",\"state\":\"active\"}\n",
        )
        .unwrap();
        assert_eq!(
            resolve_write_store_path(Some((&daemon_dir, &skill_dir)), None, None),
            Err(CoachWriteError::UnsupportedStoreFormat)
        );
        let sibling_json = daemon_dir.join("coach-lessons.json");
        let err_shadow = propose_lesson_in_path(
            &sibling_json,
            &ProposeLessonRequest {
                proposer: "agent_a".to_owned(),
                claim: "Must not shadow jsonl".to_owned(),
                category: "security".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: None,
            },
        );
        assert_eq!(err_shadow, Err(CoachWriteError::UnsupportedStoreFormat));
        assert!(!sibling_json.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_lock_retry_waits_cleanly_and_serializes_writes() {
        use std::sync::{Arc, Barrier};

        let root = temp_root("fw-coach-lock-retry");
        let path = root.join("coach-lessons.json");
        let lock_path = root.join(STORE_LOCK_FILE);

        // 1) Hold the lock briefly on a background thread; propose should retry and succeed.
        let guard = lock(&lock_path).unwrap().expect("initial lock acquired");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            drop(guard);
        });
        let p = propose_lesson_in_path(
            &path,
            &ProposeLessonRequest {
                proposer: "agent_waiter".to_owned(),
                claim: "Wait cleanly for lock release instead of 503".to_owned(),
                category: "reliability".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: None,
            },
        )
        .expect("propose should succeed after lock is released");
        releaser.join().unwrap();
        assert_eq!(p.lesson.id, "L000001");

        // 2) Bounded timeout fails closed with Unavailable when lock is held past deadline.
        let held = lock(&lock_path).unwrap().expect("hold lock for timeout test");
        let timed_out = acquire_store_lock(
            &lock_path,
            Duration::from_millis(45),
            Duration::from_millis(10),
        );
        assert!(matches!(timed_out, Err(CoachWriteError::Unavailable)));
        drop(held);

        // 3) Multiple concurrent propose calls all succeed with unique IDs and zero lost writes.
        let workers = 4usize;
        let barrier = Arc::new(Barrier::new(workers));
        let mut handles = Vec::with_capacity(workers);
        for idx in 0..workers {
            let p_clone = path.clone();
            let b_clone = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b_clone.wait();
                propose_lesson_in_path(
                    &p_clone,
                    &ProposeLessonRequest {
                        proposer: format!("worker_{idx}"),
                        claim: format!("Concurrent lesson claim number {idx}"),
                        category: "concurrency".to_owned(),
                        title: None,
                        op: None,
                        nodes: vec![],
                        note: None,
                        expected_seq: None,
                    },
                )
            }));
        }
        let mut ids = HashSet::new();
        for h in handles {
            let resp = h.join().unwrap().expect("concurrent propose succeeded");
            assert!(ids.insert(resp.lesson.id));
        }
        assert_eq!(ids.len(), workers);
        let snap = load_snapshot_from_path(&path, None).unwrap();
        assert_eq!(snap.lessons.len(), 1 + workers);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_preserves_pending_l2_and_extra_fields_and_requires_string_proposer_on_verify() {
        let root = temp_root("fw-coach-preserve-l2");
        let path = root.join("coach-lessons.json");

        // Seed store with pending_l2, extra top-level metadata, extra per-record fields,
        // a proposed record lacking proposer, and a valid proposed record.
        let initial = json!({
            "schema_version": SCHEMA_VERSION,
            "available": true,
            "updated_at": "2026-12-10T00:00:00Z",
            "custom_meta": { "source": "coach-loop" },
            "lessons": [
                {
                    "id": "L000001",
                    "title": "Existing active lesson",
                    "claim": "Keep extra record fields intact",
                    "category": "ops",
                    "tier": "L3",
                    "state": "active",
                    "nodes": ["node-a"],
                    "proposer": "agent_a",
                    "verifier": "agent_b",
                    "created_at": "2026-12-01T00:00:00Z",
                    "evidence": ["ci-run-42"]
                },
                {
                    "id": "L000002",
                    "title": "Missing proposer draft",
                    "claim": "Draft without proposer must fail closed on verify",
                    "category": "security",
                    "tier": "L3",
                    "state": "proposed",
                    "nodes": []
                },
                {
                    "id": "L000003",
                    "title": "Valid draft",
                    "claim": "Draft with valid proposer and extra fields",
                    "category": "security",
                    "tier": "L3",
                    "state": "proposed",
                    "nodes": ["gate-core"],
                    "proposer": "agent_a",
                    "ticket": "FW-999"
                }
            ],
            "pending_l2": [
                {
                    "id": "L000010",
                    "title": "Pending L2 rule",
                    "claim": "Requires human founder approval",
                    "category": "policy",
                    "tier": "L2",
                    "state": "l2_pending",
                    "nodes": ["policy-root"]
                }
            ]
        });
        fs::write(&path, serde_json::to_vec_pretty(&initial).unwrap()).unwrap();

        // 1) Verifying a proposed lesson with missing proposer fails closed (never bypasses proposer != verifier).
        let missing_proposer = verify_lesson_in_path(
            &path,
            &VerifyLessonRequest {
                lesson_id: "L000002".to_owned(),
                verifier: "agent_b".to_owned(),
                supported: true,
                activate: Some(true),
                tier: None,
                note: None,
            },
        );
        assert_eq!(missing_proposer, Err(CoachWriteError::InvalidStateTransition));

        // 2) Propose a new lesson: ID avoids pending_l2 collision (L000011) and preserves pending_l2 + extras.
        let p = propose_lesson_in_path(
            &path,
            &ProposeLessonRequest {
                proposer: "agent_c".to_owned(),
                claim: "Brand new engineering lesson".to_owned(),
                category: "engineering".to_owned(),
                title: None,
                op: None,
                nodes: vec![],
                note: None,
                expected_seq: None,
            },
        )
        .unwrap();
        assert_eq!(p.lesson.id, "L000011");

        // 3) Verify L000003 with cross-actor verifier preserves extra record field ("ticket") and pending_l2.
        let v = verify_lesson_in_path(
            &path,
            &VerifyLessonRequest {
                lesson_id: "L000003".to_owned(),
                verifier: "agent_b".to_owned(),
                supported: true,
                activate: Some(true),
                tier: None,
                note: Some("Verified cleanly".to_owned()),
            },
        )
        .unwrap();
        assert_eq!(v.lesson.state, "active");

        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["updated_at"], "2026-12-10T00:00:00Z");
        assert_eq!(raw["custom_meta"]["source"], "coach-loop");
        assert_eq!(raw["pending_l2"].as_array().unwrap().len(), 1);
        assert_eq!(raw["pending_l2"][0]["id"], "L000010");

        let lessons = raw["lessons"].as_array().unwrap();
        let l1 = lessons.iter().find(|l| l["id"] == "L000001").unwrap();
        assert_eq!(l1["created_at"], "2026-12-01T00:00:00Z");
        assert_eq!(l1["evidence"][0], "ci-run-42");
        let l3 = lessons.iter().find(|l| l["id"] == "L000003").unwrap();
        assert_eq!(l3["ticket"], "FW-999");

        // 4) Non-string proposer in store fails closed with Unavailable.
        let bad_proposer = json!({
            "schema_version": SCHEMA_VERSION,
            "available": true,
            "lessons": [
                {
                    "id": "L000001",
                    "claim": "Non-string proposer",
                    "category": "security",
                    "state": "proposed",
                    "proposer": 12345
                }
            ]
        });
        fs::write(&path, serde_json::to_vec_pretty(&bad_proposer).unwrap()).unwrap();
        let err_non_str = verify_lesson_in_path(
            &path,
            &VerifyLessonRequest {
                lesson_id: "L000001".to_owned(),
                verifier: "agent_b".to_owned(),
                supported: true,
                activate: Some(true),
                tier: None,
                note: None,
            },
        );
        assert_eq!(err_non_str, Err(CoachWriteError::Unavailable));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn http_loopback_propose_and_verify_enforce_auth_method_and_roundtrip() {
        use crate::http::{BearerToken, LoopbackServer, Snapshot, route_with_auth};
        use std::{
            io::{Read, Write},
            net::TcpStream,
            time::{Duration, Instant},
        };

        let secret = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(secret).unwrap();
        let status_val = json!({});
        let snap = Snapshot {
            status: &status_val,
            providers: &status_val,
        };

        // Unauthenticated requests to propose/verify must return 401 before method/body checks.
        for path in [COACH_LESSONS_PROPOSE_PATH, COACH_LESSONS_VERIFY_PATH] {
            let unauth = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let resp = route_with_auth(unauth.as_bytes(), &snap, Some(&token));
            assert_eq!(resp.status, 401);
            assert_eq!(resp.header("www-authenticate"), Some("Bearer"));
            let no_tok = route_with_auth(unauth.as_bytes(), &snap, None);
            assert_eq!(no_tok.status, 401);

            let wrong_method = format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            );
            let mresp = route_with_auth(wrong_method.as_bytes(), &snap, Some(&token));
            assert_eq!(mresp.status, 405);
            assert_eq!(mresp.header("allow"), Some("POST"));
        }

        // Real TCP loopback roundtrip.
        let root = temp_root("fw-coach-http-write");
        let daemon = root.join("daemon");
        let skill = root.join("skill");
        fs::create_dir_all(&daemon).unwrap();
        fs::create_dir_all(&skill).unwrap();

        let server = LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_rw_options(daemon.clone(), skill);

        let exchange = |request: Vec<u8>| -> String {
            let addr = server.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&request).unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let until = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < until {
                server.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            String::from_utf8(client.join().unwrap()).unwrap()
        };

        let post_json = |path: &str, body: &str| {
            format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_bytes()
        };

        // 1) Propose -> 201 Created, seq = 1.
        let propose_body = json!({
            "proposer": "worker_a",
            "claim": "Always run targeted cargo tests before pushing",
            "category": "engineering",
            "node_ids": ["gate-core"],
            "expected_seq": 0
        })
        .to_string();
        let p_resp = exchange(post_json(COACH_LESSONS_PROPOSE_PATH, &propose_body));
        assert!(p_resp.starts_with("HTTP/1.1 201"));
        let (_, p_body) = p_resp.split_once("\r\n\r\n").unwrap();
        let p_json: Value = serde_json::from_str(p_body).unwrap();
        assert_eq!(p_json["seq"], 1);
        assert_eq!(p_json["lesson"]["id"], "L000001");
        assert_eq!(p_json["lesson"]["state"], "proposed");

        // 1b) Stale expected_seq -> 409 Conflict seq_conflict.
        let stale_body = json!({
            "proposer": "worker_b",
            "claim": "Should conflict on stale expected_seq",
            "category": "engineering",
            "expected_seq": 0
        })
        .to_string();
        let c_resp = exchange(post_json(COACH_LESSONS_PROPOSE_PATH, &stale_body));
        assert!(c_resp.starts_with("HTTP/1.1 409"));
        assert!(c_resp.contains("\"code\":\"seq_conflict\""));

        // 1c) Matching expected_seq -> 201 Created, seq = 2, audit_log recorded.
        let propose_body_2 = json!({
            "proposer": "worker_b",
            "claim": "Check audit log entries after propose",
            "category": "engineering",
            "expected_seq": 1
        })
        .to_string();
        let p2_resp = exchange(post_json(COACH_LESSONS_PROPOSE_PATH, &propose_body_2));
        assert!(p2_resp.starts_with("HTTP/1.1 201"));
        let (_, p2_body) = p2_resp.split_once("\r\n\r\n").unwrap();
        let p2_json: Value = serde_json::from_str(p2_body).unwrap();
        assert_eq!(p2_json["seq"], 2);
        assert_eq!(p2_json["lesson"]["id"], "L000002");

        // 2) POST /v1/coach/lessons/verify always fails closed over loopback HTTP with
        //    403 pinned_verifier_required, even with valid bearer auth and distinct proposer/verifier.
        for verify_body in [
            json!({
                "lesson_id": "L000001",
                "verifier": "worker_a",
                "supported": true
            })
            .to_string(),
            json!({
                "lesson_id": "L000001",
                "verifier": "reviewer_b",
                "supported": true,
                "activate": true,
                "note": "Checked against CI logs"
            })
            .to_string(),
        ] {
            let v_resp = exchange(post_json(COACH_LESSONS_VERIFY_PATH, &verify_body));
            assert!(v_resp.starts_with("HTTP/1.1 403"));
            let (_, v_body) = v_resp.split_once("\r\n\r\n").unwrap();
            let v_json: Value = serde_json::from_str(v_body).unwrap();
            assert_eq!(v_json["error"]["code"], "pinned_verifier_required");
            assert_eq!(
                v_json["error"]["message"],
                "lesson verification requires a pinned MCP server identity (use fw-mcp lesson_verify)"
            );
        }

        // 3) Verify on-disk store reflects seq = 2, audit_log, and zero active lessons.
        let disk_raw: Value =
            serde_json::from_slice(&fs::read(daemon.join("coach-lessons.json")).unwrap()).unwrap();
        assert_eq!(disk_raw["seq"], 2);
        let audit = disk_raw["audit_log"].as_array().unwrap();
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[0]["seq"], 1);
        assert_eq!(audit[0]["op"], "propose");
        assert_eq!(audit[0]["id"], "L000001");
        assert_eq!(audit[0]["proposer"], "worker_a");
        assert!(audit[0]["ts"].as_str().is_some_and(|ts| !ts.is_empty()));
        assert_eq!(audit[1]["seq"], 2);
        assert_eq!(audit[1]["op"], "propose");
        assert_eq!(audit[1]["id"], "L000002");
        assert_eq!(audit[1]["proposer"], "worker_b");

        let get_req = format!(
            "GET /v1/coach/lessons?state=active HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
        )
        .into_bytes();
        let g_resp = exchange(get_req);
        assert!(g_resp.starts_with("HTTP/1.1 200"));
        let (_, g_body) = g_resp.split_once("\r\n\r\n").unwrap();
        let g_json: Value = serde_json::from_str(g_body).unwrap();
        assert_eq!(g_json["active_count"], 0);
        assert_eq!(g_json["lessons"].as_array().unwrap().len(), 0);

        let _ = fs::remove_dir_all(&root);
    }

    fn create_sqlite_fixture(db_path: &Path, sql: &str) -> bool {
        let exe = if cfg!(windows) { "python" } else { "python3" };
        let script = r#"import sqlite3, sys
from pathlib import Path
p = Path(sys.argv[1])
p.parent.mkdir(parents=True, exist_ok=True)
con = sqlite3.connect(str(p))
try:
    con.executescript(sys.argv[2])
    con.commit()
finally:
    con.close()"#;
        let Ok(out) = std::process::Command::new(exe)
            .args(["-I", "-X", "utf8", "-c", script])
            .arg(db_path.as_os_str())
            .arg(sql)
            .output()
        else {
            return false;
        };
        out.status.success()
    }

    #[test]
    fn sqlite_fallback_populates_snapshot_and_http_coach_lessons_when_json_absent() {
        use crate::http::{BearerToken, LoopbackServer, Snapshot};
        use crate::live_routes::LiveServices;
        use std::{
            io::{Read, Write},
            net::TcpStream,
            time::{Duration, Instant},
        };

        let root = temp_root("fw-coach-sqlite-fallback");
        let daemon = root.join("daemon");
        let skill = root.join("skill");
        let fw_dir = root.join("fw");
        fs::create_dir_all(&daemon).unwrap();
        fs::create_dir_all(&skill).unwrap();

        let sql = r#"
CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    lesson_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at REAL NOT NULL,
    UNIQUE (lesson_id, seq)
);
INSERT INTO events (lesson_id, seq, kind, actor, payload, created_at) VALUES
('L000001', 1, 'proposed', 'N', '{"category":"tool-op","claim":"Keep active lesson claim concise","nodes":["n1"]}', 1.0),
('L000001', 2, 'verified', 'TC', '{"verdict":{"note":"verified"}}', 2.0),
('L000001', 3, 'active', 'coach', '{"pruned":[]}', 3.0),
('L000002', 1, 'proposed', 'N', '{"category":"safety","claim":"Require owner signoff for L2","nodes":["owner"]}', 4.0),
('L000002', 2, 'verified', 'TC', '{"verdict":{"note":"l2"}}', 5.0),
('L000002', 3, 'l2_pending', 'coach', '{"reasons":["policy"]}', 6.0),
('L000003', 1, 'proposed', 'N', '{"category":"build","claim":"Use locked cargo builds","nodes":["gate-core"]}', 7.0),
('L000003', 2, 'verified', 'TC', '{"verdict":{"note":"ok"}}', 8.0),
('L000003', 3, 'l2_pending', 'coach', '{"reasons":["policy"]}', 9.0),
('L000003', 4, 'approved', 'operator', '{}', 10.0),
('L000004', 1, 'proposed', 'N', '{"category":"review","claim":"Pending draft claim","nodes":[]}', 11.0);
"#;

        let fw_db = fw_dir.join("lessons").join("lessons.sqlite3");
        if create_sqlite_fixture(&fw_db, sql) {
            // 1) HTTP GET /v1/coach/lessons falls back to fw_dir/lessons/lessons.sqlite3 when JSON/JSONL are absent.
            let secret = "0123456789abcdef0123456789abcdef";
            let token = BearerToken::new(secret).unwrap();
            let status_val = json!({});
            let snap = Snapshot {
                status: &status_val,
                providers: &status_val,
            };
            let server = LoopbackServer::bind(0, Some(token))
                .unwrap()
                .with_rw_options(daemon.clone(), skill.clone())
                .with_live_services(LiveServices::new().with_fw_dir(&fw_dir));

            let exchange = |path_and_query: &str| -> String {
                let req = format!(
                    "GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
                )
                .into_bytes();
                let addr = server.local_addr().unwrap();
                let client = std::thread::spawn(move || {
                    let mut stream = TcpStream::connect(addr).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    stream.write_all(&req).unwrap();
                    let mut bytes = Vec::new();
                    stream.read_to_end(&mut bytes).unwrap();
                    bytes
                });
                let until = Instant::now() + Duration::from_secs(2);
                while !client.is_finished() && Instant::now() < until {
                    server.serve_one(&snap).unwrap();
                    std::thread::sleep(Duration::from_millis(2));
                }
                String::from_utf8(client.join().unwrap()).unwrap()
            };

            let resp = exchange("/v1/coach/lessons");
            assert!(resp.starts_with("HTTP/1.1 200"), "resp={resp}");
            let (_, body) = resp.split_once("\r\n\r\n").unwrap();
            let parsed: Value = serde_json::from_str(body).unwrap();
            assert_eq!(parsed["available"], true);
            assert_eq!(parsed["active_count"], 1);
            assert_eq!(parsed["approved_count"], 1);
            assert_eq!(parsed["pending_l2_count"], 1);
            assert_eq!(parsed["lessons"].as_array().unwrap().len(), 4);
            assert_eq!(parsed["pending_l2"].as_array().unwrap().len(), 1);
            assert_eq!(parsed["pending_l2"][0]["id"], "L000002");

            let filtered = exchange("/v1/coach/lessons?state=approved");
            assert!(filtered.starts_with("HTTP/1.1 200"));
            let (_, fbody) = filtered.split_once("\r\n\r\n").unwrap();
            let fparsed: Value = serde_json::from_str(fbody).unwrap();
            assert_eq!(fparsed["active_count"], 1);
            assert_eq!(fparsed["approved_count"], 1);
            assert_eq!(fparsed["lessons"].as_array().unwrap().len(), 1);
            assert_eq!(fparsed["lessons"][0]["id"], "L000003");

            // 2) load_snapshot_for_dirs also falls back to skill_dir/lessons/lessons.sqlite3.
            let skill_db = skill.join("lessons").join("lessons.sqlite3");
            assert!(create_sqlite_fixture(&skill_db, sql));
            let dir_snap = load_snapshot_for_dirs(&daemon, &skill, None).unwrap();
            assert!(dir_snap.available);
            assert_eq!(dir_snap.active_count, Some(1));
            assert_eq!(dir_snap.approved_count, Some(1));
            assert_eq!(dir_snap.pending_l2_count, Some(1));
            assert_eq!(dir_snap.lessons.len(), 4);

            // 3) JSON store takes precedence over SQLite fallback when present.
            fs::write(
                daemon.join("coach-lessons.json"),
                serde_json::to_vec(&json!({
                    "lessons": [{
                        "id": "L900001",
                        "claim": "JSON precedence lesson",
                        "category": "ops",
                        "state": "active"
                    }]
                }))
                .unwrap(),
            )
            .unwrap();
            let json_snap = load_snapshot_for_dirs(&daemon, &skill, None).unwrap();
            assert_eq!(json_snap.lessons.len(), 1);
            assert_eq!(json_snap.lessons[0].id, "L900001");
            fs::remove_file(daemon.join("coach-lessons.json")).unwrap();

            // 4) Corrupt SQLite store fails closed (Err -> 503 over HTTP).
            fs::write(&skill_db, b"not a sqlite database").unwrap();
            assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());
            let corrupt_resp = exchange("/v1/coach/lessons");
            assert!(corrupt_resp.starts_with("HTTP/1.1 503"));
            fs::remove_dir_all(skill.join("lessons")).unwrap();
        }

        // 5) Redirected lessons/ directory fails closed even when no JSON/JSONL exists.
        let _ = fs::remove_dir_all(skill.join("lessons"));
        let target = root.join("redirect-target");
        fs::create_dir_all(&target).unwrap();
        let redirect = RedirectGuard::new(skill.join("lessons"), &target);
        assert!(load_snapshot_for_dirs(&daemon, &skill, None).is_err());
        drop(redirect);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn propose_fails_closed_on_sqlite_store_without_shadowing_or_creating_json() {
        use crate::http::{BearerToken, LoopbackServer, Snapshot};
        use crate::live_routes::LiveServices;
        use std::{
            io::{Read, Write},
            net::TcpStream,
            time::{Duration, Instant},
        };

        let root = temp_root("fw-coach-propose-sqlite-fc");
        let secret = "0123456789abcdef0123456789abcdef";
        let token = BearerToken::new(secret).unwrap();
        let status_val = json!({});
        let snap = Snapshot {
            status: &status_val,
            providers: &status_val,
        };
        let propose_body = json!({
            "proposer": "worker_a",
            "claim": "Must not shadow active SQLite lesson store",
            "category": "security"
        })
        .to_string();
        let verify_body = json!({
            "lesson_id": "L000001",
            "verifier": "reviewer_b",
            "supported": true
        })
        .to_string();

        // (a) POST /v1/coach/lessons/propose fails closed (409 unsupported_store_format)
        // when lessons/lessons.sqlite3 exists in fw_dir, daemon_dir, or skill_dir,
        // without creating coach-lessons.json.
        for label in ["fw", "daemon", "skill"] {
            let case_root = root.join(label);
            let daemon = case_root.join("daemon");
            let skill = case_root.join("skill");
            let fw_dir = case_root.join("fw");
            fs::create_dir_all(&daemon).unwrap();
            fs::create_dir_all(&skill).unwrap();
            fs::create_dir_all(&fw_dir).unwrap();

            let db_dir = match label {
                "fw" => &fw_dir,
                "daemon" => &daemon,
                "skill" => &skill,
                _ => unreachable!(),
            };
            let db_path = db_dir.join("lessons").join("lessons.sqlite3");
            fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            fs::write(&db_path, b"SQLite format 3\0").unwrap();

            assert_eq!(
                resolve_write_store_path(Some((&daemon, &skill)), Some(&fw_dir), None),
                Err(CoachWriteError::UnsupportedStoreFormat)
            );

            let server = LoopbackServer::bind(0, Some(token.clone()))
                .unwrap()
                .with_rw_options(daemon.clone(), skill.clone())
                .with_live_services(LiveServices::new().with_fw_dir(&fw_dir));

            let exchange = |path: &str, body: &str| -> String {
                let req = format!(
                    "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .into_bytes();
                let addr = server.local_addr().unwrap();
                let client = std::thread::spawn(move || {
                    let mut stream = TcpStream::connect(addr).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    stream.write_all(&req).unwrap();
                    let mut bytes = Vec::new();
                    stream.read_to_end(&mut bytes).unwrap();
                    bytes
                });
                let until = Instant::now() + Duration::from_secs(2);
                while !client.is_finished() && Instant::now() < until {
                    server.serve_one(&snap).unwrap();
                    std::thread::sleep(Duration::from_millis(2));
                }
                String::from_utf8(client.join().unwrap()).unwrap()
            };

            let p_resp = exchange(COACH_LESSONS_PROPOSE_PATH, &propose_body);
            assert!(p_resp.starts_with("HTTP/1.1 409"), "case={label} resp={p_resp}");
            let (_, p_json_raw) = p_resp.split_once("\r\n\r\n").unwrap();
            let p_json: Value = serde_json::from_str(p_json_raw).unwrap();
            assert_eq!(p_json["error"]["code"], "unsupported_store_format");
            assert!(!daemon.join("coach-lessons.json").exists());
            assert!(!skill.join("coach-lessons.json").exists());

            // POST /v1/coach/lessons/verify continues to fail closed with 403 pinned_verifier_required.
            let v_resp = exchange(COACH_LESSONS_VERIFY_PATH, &verify_body);
            assert!(v_resp.starts_with("HTTP/1.1 403"), "case={label} resp={v_resp}");
            let (_, v_json_raw) = v_resp.split_once("\r\n\r\n").unwrap();
            let v_json: Value = serde_json::from_str(v_json_raw).unwrap();
            assert_eq!(v_json["error"]["code"], "pinned_verifier_required");

            // mutate_json_store also fails closed when creating default coach-lessons.json
            // alongside nested lessons/lessons.sqlite3.
            let sibling_json = db_dir.join("coach-lessons.json");
            let err_sibling = propose_lesson_in_path(
                &sibling_json,
                &ProposeLessonRequest {
                    proposer: "worker_a".to_owned(),
                    claim: "Must not shadow nested sqlite".to_owned(),
                    category: "security".to_owned(),
                    title: None,
                    op: None,
                    nodes: vec![],
                    note: None,
                    expected_seq: None,
                },
            );
            assert_eq!(err_sibling, Err(CoachWriteError::UnsupportedStoreFormat));
            assert!(!sibling_json.exists());
        }

        // (b) Direct .sqlite3 path rejection in propose_lesson_in_path & verify_lesson_in_path.
        let direct_db = root.join("direct").join("lessons.sqlite3");
        fs::create_dir_all(direct_db.parent().unwrap()).unwrap();
        fs::write(&direct_db, b"SQLite format 3\0").unwrap();
        assert_eq!(
            propose_lesson_in_path(
                &direct_db,
                &ProposeLessonRequest {
                    proposer: "worker_a".to_owned(),
                    claim: "Reject direct sqlite propose".to_owned(),
                    category: "security".to_owned(),
                    title: None,
                    op: None,
                    nodes: vec![],
                    note: None,
                    expected_seq: None,
                },
            ),
            Err(CoachWriteError::UnsupportedStoreFormat)
        );
        assert_eq!(
            verify_lesson_in_path(
                &direct_db,
                &VerifyLessonRequest {
                    lesson_id: "L000001".to_owned(),
                    verifier: "reviewer_b".to_owned(),
                    supported: true,
                    activate: Some(true),
                    tier: None,
                    note: None,
                },
            ),
            Err(CoachWriteError::UnsupportedStoreFormat)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sqlite_missing_events_table_fails_closed_with_503() {
        use crate::http::{BearerToken, LoopbackServer, Snapshot};
        use crate::live_routes::LiveServices;
        use std::{
            io::{Read, Write},
            net::TcpStream,
            time::{Duration, Instant},
        };

        let root = temp_root("fw-coach-sqlite-no-events");
        let daemon = root.join("daemon");
        let skill = root.join("skill");
        let fw_dir = root.join("fw");
        fs::create_dir_all(&daemon).unwrap();
        fs::create_dir_all(&skill).unwrap();

        let fw_db = fw_dir.join("lessons").join("lessons.sqlite3");
        if create_sqlite_fixture(&fw_db, "CREATE TABLE other_table (id INTEGER PRIMARY KEY);") {
            assert!(load_sqlite_snapshot_in_dir(&fw_dir, None).is_err());
            assert!(load_snapshot_from_path(&fw_db, None).is_err());

            let secret = "0123456789abcdef0123456789abcdef";
            let token = BearerToken::new(secret).unwrap();
            let status_val = json!({});
            let snap = Snapshot {
                status: &status_val,
                providers: &status_val,
            };
            let server = LoopbackServer::bind(0, Some(token))
                .unwrap()
                .with_rw_options(daemon, skill)
                .with_live_services(LiveServices::new().with_fw_dir(&fw_dir));

            let req = format!(
                "GET /v1/coach/lessons HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {secret}\r\n\r\n"
            )
            .into_bytes();
            let addr = server.local_addr().unwrap();
            let client = std::thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream.write_all(&req).unwrap();
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes).unwrap();
                bytes
            });
            let until = Instant::now() + Duration::from_secs(2);
            while !client.is_finished() && Instant::now() < until {
                server.serve_one(&snap).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            let resp = String::from_utf8(client.join().unwrap()).unwrap();
            assert!(resp.starts_with("HTTP/1.1 503"), "resp={resp}");
            let (_, body) = resp.split_once("\r\n\r\n").unwrap();
            let parsed: Value = serde_json::from_str(body).unwrap();
            assert_eq!(parsed["error"]["code"], "coach_lessons_unavailable");
        }

        let _ = fs::remove_dir_all(&root);
    }
}
