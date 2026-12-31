//! Persistent Human-in-the-Loop approval inbox at `<state_dir>/approval_inbox.json`.
//! Only an operator decision (or explicit expiry) resolves a request. Every path fails
//! closed; response shapes match the desktop `ApprovalInboxPanel` model.
#![forbid(unsafe_code)]

use crate::storage::{
    atomic, ensure_dir_no_reparse, nonce, read, regular_exists_no_follow, verify_dir_no_reparse,
};
use chrono::{DateTime, SecondsFormat};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf};

/// File name inside `<state_dir>` where the inbox is persisted.
pub const APPROVAL_INBOX_FILE_NAME: &str = "approval_inbox.json";
/// Route path for listing pending approvals (decide: `{path}/{id}/decide`).
pub const APPROVAL_INBOX_PATH: &str = "/v1/approvals";
/// Runtime requests; actions are `{path}/{id}/cancel` and `{path}/{id}/consume`.
pub const RUNTIME_REQUESTS_PATH: &str = "/v1/runtime-requests";
pub const APPROVAL_INBOX_SCHEMA_VERSION: u8 = 1;
/// Maximum undecided requests; further enqueues are refused (429).
pub const MAX_PENDING_APPROVALS: usize = 256;
/// Maximum retained records; the oldest decided records are pruned first.
pub const MAX_APPROVAL_RECORDS: usize = 1024;
pub const MAX_APPROVAL_INBOX_FILE_BYTES: usize = 1 << 20;
pub const MAX_APPROVAL_DECIDE_BODY_BYTES: usize = 4 * 1024;
/// Text caps mirror the panel's `MAX_TITLE_LENGTH` / `MAX_PREVIEW_LENGTH` / `MAX_FIELD_LENGTH`.
pub const MAX_APPROVAL_TITLE_LEN: usize = 80;
pub const MAX_APPROVAL_SUMMARY_LEN: usize = 240;
pub const MAX_APPROVAL_FIELD_LEN: usize = 64;
pub const MAX_APPROVAL_NOTE_LEN: usize = 500;
/// Prefix of daemon-issued approval ids.
pub const APPROVAL_ID_PREFIX: &str = "apr-";

const HTTP_OK: u16 = 200;
const HTTP_BAD_REQUEST: u16 = 400;
const HTTP_NOT_FOUND: u16 = 404;
const HTTP_METHOD_NOT_ALLOWED: u16 = 405;
const HTTP_CONFLICT: u16 = 409;
const HTTP_PAYLOAD_TOO_LARGE: u16 = 413;
const HTTP_TOO_MANY_REQUESTS: u16 = 429;
const HTTP_UNAVAILABLE: u16 = 503;
const LIST_METHODS: &str = "GET, HEAD";
const DECIDE_METHODS: &str = "POST";

mod routes;
pub(crate) use routes::respond_owner_list;
pub use routes::{respond_approval_decide, respond_approval_list};
mod runtime;
pub use runtime::{CancelRecord, ConsumeInput, RequestBinding, RuntimeFilter, RuntimeRequestKind};
mod runtime_routes;
pub(crate) use runtime_routes::T3_CARD_ID_PREFIX;
pub use runtime_routes::{
    MAX_RUNTIME_REQUEST_BODY_BYTES, RuntimeRequestAction,
    respond_runtime_request_action, respond_runtime_requests,
};

/// Categories only a human may decide (mirrors `APPROVAL_CATEGORIES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalCategory {
    OutboundConnector,
    ProdDeploy,
    CoachLesson,
    SecretRotation,
    PolicyChange,
}

/// Request risk (mirrors `APPROVAL_RISKS`); declaration order is the sort rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRisk {
    Low,
    Medium,
    High,
    Critical,
}

pub use fw_contract::payload::{ApprovalDecision, DecisionInput};

/// Fail-closed errors: 503 store, 400 input, 404, 409 decided/stale/bound, 429 queue full.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalError {
    StoreUnavailable,
    InvalidInput(&'static str),
    NotFound,
    AlreadyDecided,
    Stale { current_revision: String },
    QueueFull,
    /// The request expired before it was decided or consumed.
    Expired,
    /// The request was cancelled or superseded; `reason` says which.
    Cancelled { reason: String },
    /// The prompt, run or action fingerprint differs from the bound one.
    FingerprintMismatch(&'static str),
    /// The approval was already used once.
    AlreadyConsumed,
    /// Pending, rejected or expired: nothing may execute.
    NotGranted,
}

/// A producer's new approval request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewApproval {
    pub category: ApprovalCategory,
    pub risk: ApprovalRisk,
    pub title: String,
    pub summary: String,
    pub requested_by: String,
}

/// Recorded outcome of a decided request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionRecord {
    pub decision: ApprovalDecision,
    pub attempt_id: String,
    pub actor: String,
    pub note: Option<String>,
    pub decided_at_ms: i64,
    /// Answer text for a clarification or plan-decision request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
}

/// One persisted approval request; pending while `decided` is `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRecord {
    pub id: String,
    pub revision: String,
    pub category: ApprovalCategory,
    pub risk: ApprovalRisk,
    pub title: String,
    pub summary: String,
    pub requested_by: String,
    pub requested_at_ms: i64,
    pub decided: Option<DecisionRecord>,
    /// Optional prompt/run/action binding. Absent on records written before 0.4.0.
    #[serde(default, skip_serializing_if = "RequestBinding::is_unbound")]
    pub binding: RequestBinding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<CancelRecord>,
    /// Set once when an executor consumes the approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at_ms: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxFile<T = Vec<ApprovalRecord>> {
    schema_version: u8,
    items: T,
}

impl ApprovalRecord {
    /// Wire shape consumed by the panel's `normalizeApprovalRequest`.
    #[must_use]
    pub fn to_wire(&self) -> Value {
        self.to_wire_at(chrono::Utc::now().timestamp_millis())
    }

    /// Wire shape with the lifecycle `state` evaluated at `now_ms`. Unbound legacy
    /// records keep the original panel shape plus `state`.
    #[must_use]
    pub fn to_wire_at(&self, now_ms: i64) -> Value {
        let mut wire = json!({
            "id": self.id, "revision": self.revision, "category": self.category,
            "risk": self.risk, "title": self.title, "summary": self.summary,
            "requested_by": self.requested_by, "requested_at": rfc3339(self.requested_at_ms),
            "state": self.state(now_ms),
        });
        self.binding.extend_wire(&mut wire);
        wire
    }

    /// Open requests can still be decided or consumed.
    pub(crate) fn is_open(&self) -> bool {
        self.cancelled.is_none() && self.consumed_at_ms.is_none()
    }

    fn closed_at_ms(&self) -> Option<i64> {
        let cancelled = self.cancelled.as_ref().map(|c| c.at_ms);
        cancelled
            .or(self.consumed_at_ms)
            .or(self.decided.as_ref().map(|d| d.decided_at_ms))
    }

    fn is_valid(&self) -> bool {
        let decided_ok = self.decided.as_ref().is_none_or(|d| {
            valid_field(&d.attempt_id)
                && valid_field(&d.actor)
                && valid_note(d.note.as_deref())
                && runtime::valid_response(d.response.as_deref())
        });
        valid_id(&self.id)
            && valid_field(&self.revision)
            && self.requested_at_ms >= 0
            && validate_new_fields(&self.title, &self.summary, &self.requested_by).is_ok()
            && decided_ok
            && self.binding.is_valid()
            && self.cancelled.as_ref().is_none_or(|c| valid_field(&c.reason))
    }
}

fn rfc3339(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

fn unavailable<E>(_: E) -> ApprovalError {
    ApprovalError::StoreUnavailable
}

fn limits(max_bytes: usize) -> Limits {
    Limits {
        max_bytes,
        ..Limits::default()
    }
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn valid_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max && s.trim() == s && !has_control(s)
}

fn valid_field(s: &str) -> bool {
    valid_text(s, MAX_APPROVAL_FIELD_LEN)
}

fn valid_id(s: &str) -> bool {
    s.starts_with(APPROVAL_ID_PREFIX) && valid_field(s)
}

fn valid_note(note: Option<&str>) -> bool {
    note.is_none_or(|s| s.chars().count() <= MAX_APPROVAL_NOTE_LEN && !has_control(s))
}

fn validate_new_fields(title: &str, summary: &str, by: &str) -> Result<(), ApprovalError> {
    if !valid_text(title, MAX_APPROVAL_TITLE_LEN) {
        return Err(ApprovalError::InvalidInput("invalid_title"));
    }
    if summary.chars().count() > MAX_APPROVAL_SUMMARY_LEN || has_control(summary) {
        return Err(ApprovalError::InvalidInput("invalid_summary"));
    }
    if !valid_field(by) {
        return Err(ApprovalError::InvalidInput("invalid_requested_by"));
    }
    Ok(())
}

fn validate_decision(input: &DecisionInput) -> Result<(), ApprovalError> {
    let checks = [
        (valid_field(&input.revision), "invalid_revision"),
        (valid_field(&input.attempt_id), "invalid_attempt_id"),
        (valid_field(&input.actor), "invalid_actor"),
        (valid_note(input.note.as_deref()), "invalid_note"),
        (runtime::valid_response(input.response.as_deref()), "invalid_response"),
        (
            input.action_sha256.as_deref().is_none_or(runtime::valid_sha256),
            "invalid_action_sha256",
        ),
    ];
    match checks.into_iter().find(|(ok, _)| !ok) {
        Some((_, code)) => Err(ApprovalError::InvalidInput(code)),
        None => Ok(()),
    }
}

/// Atomic, fail-closed store for `<state_dir>/approval_inbox.json`.
#[derive(Debug, Clone)]
pub struct ApprovalInboxStore {
    pub(crate) push: std::sync::Weak<crate::push_notify::PushSender>,
    state_dir: PathBuf,
}

enum Reuse {
    Never,
    Pending,
    NotificationRetry,
}

impl ApprovalInboxStore {
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            push: Default::default(),
        }
    }

    /// Resolved `<state_dir>/approval_inbox.json` path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.state_dir.join(APPROVAL_INBOX_FILE_NAME)
    }

    fn write_lock(&self) -> Result<fw_core::storage::SidecarLock, ApprovalError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        crate::storage::store_lock(&self.path().with_extension("lock")).map_err(unavailable)
    }

    // Corrupt, oversized, duplicate-id, or redirected stores are unavailable, never repaired.
    fn load(&self) -> Result<Vec<ApprovalRecord>, ApprovalError> {
        verify_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let path = self.path();
        if !regular_exists_no_follow(&path).map_err(unavailable)? {
            return Ok(Vec::new());
        }
        let bytes = read(&path, MAX_APPROVAL_INBOX_FILE_BYTES).map_err(unavailable)?;
        let value = parse_strict(&bytes, limits(MAX_APPROVAL_INBOX_FILE_BYTES));
        let file: InboxFile =
            serde_json::from_value(value.map_err(unavailable)?).map_err(unavailable)?;
        let mut ids = HashSet::new();
        let ok = file.schema_version == APPROVAL_INBOX_SCHEMA_VERSION
            && file.items.len() <= MAX_APPROVAL_RECORDS
            && file
                .items
                .iter()
                .all(|r| r.is_valid() && ids.insert(r.id.as_str()));
        if ok {
            Ok(file.items)
        } else {
            Err(ApprovalError::StoreUnavailable)
        }
    }

    // Both writers append the new request or receipt last. Protect it even if
    // the clock went backwards, and preserve insertion order for equal times.
    fn save(&self, mut items: Vec<ApprovalRecord>) -> Result<(), ApprovalError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let path = self.path();
        regular_exists_no_follow(&path).map_err(unavailable)?;
        let encode = |rows: &[ApprovalRecord]| {
            serde_json::to_vec_pretty(&InboxFile {
                schema_version: APPROVAL_INBOX_SCHEMA_VERSION,
                items: rows,
            })
            .map_err(unavailable)
        };
        let mut bytes = encode(&items)?;
        if items.len() > MAX_APPROVAL_RECORDS || bytes.len() > MAX_APPROVAL_INBOX_FILE_BYTES {
            let (_, history) = items.split_last_mut().ok_or(ApprovalError::QueueFull)?;
            // Closed or decided records are evictable; open undecided ones never are.
            let evictable = |r: &ApprovalRecord| r.decided.is_some() || !r.is_open();
            history.sort_by_key(|r| (!evictable(r), r.closed_at_ms()));
            let eligible = history.partition_point(evictable);
            // Find the smallest removable prefix using exact escaped UTF-8
            // sizes. The sentinel above eligible means no safe fit.
            let mut low = items.len().saturating_sub(MAX_APPROVAL_RECORDS).max(1);
            let mut high = eligible + 1;
            // Most writes need only one eviction.
            let mut mid = low;
            while low < high {
                let candidate = encode(&items[mid..])?;
                if candidate.len() > MAX_APPROVAL_INBOX_FILE_BYTES {
                    low = mid + 1;
                } else {
                    high = mid;
                    bytes = candidate;
                }
                mid = low + (high - low) / 2;
            }
            if low > eligible {
                return Err(ApprovalError::QueueFull);
            }
        }
        atomic(&path, &bytes, None).map_err(unavailable)
    }

    /// Pending requests, riskiest first, then oldest first.
    pub fn list_pending(&self) -> Result<Vec<ApprovalRecord>, ApprovalError> {
        self.list_pending_at(chrono::Utc::now().timestamp_millis())
    }

    /// Requests waiting for input at `now_ms`: undecided, open and unexpired.
    pub fn list_pending_at(&self, now_ms: i64) -> Result<Vec<ApprovalRecord>, ApprovalError> {
        let mut pending = self.load()?;
        pending.retain(|r| r.state(now_ms) == runtime::STATE_WAITING);
        pending.sort_by_key(|r| (std::cmp::Reverse(r.risk as u8), r.requested_at_ms));
        Ok(pending)
    }

    /// Look up one request, pending or decided.
    pub fn get(&self, id: &str) -> Result<ApprovalRecord, ApprovalError> {
        let found = self.load()?.into_iter().find(|r| r.id == id);
        found.ok_or(ApprovalError::NotFound)
    }

    /// Validate and persist a new pending request with a fresh id and revision.
    pub fn enqueue_approval(
        &self,
        new: NewApproval,
        now_ms: i64,
    ) -> Result<ApprovalRecord, ApprovalError> {
        self.enqueue(new, now_ms, Reuse::Never)
    }

    pub(crate) fn review_digest(prompt: &str) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(prompt.as_bytes()))
    }

    /// Repeated guard denials for the same turn share one pending request. A
    /// recorded decision never grants permission to execute a subsequent turn.
    pub(crate) fn request_delegate_review_digest(
        &self, session: &str, fingerprint: &str, now_ms: i64,
    ) -> Result<ApprovalRecord, ApprovalError> {
        self.enqueue(Self::delegate_review(session, fingerprint), now_ms, Reuse::Pending)
    }

    /// A decision proves the notification arrived before the final hold write
    /// failed or was retried. Recovery still leaves the turn on hold.
    pub(crate) fn retry_delegate_review_digest(
        &self, session: &str, fingerprint: &str, now_ms: i64,
    ) -> Result<ApprovalRecord, ApprovalError> {
        self.enqueue(Self::delegate_review(session, fingerprint), now_ms, Reuse::NotificationRetry)
    }

    fn delegate_review(session: &str, fingerprint: &str) -> NewApproval {
        NewApproval {
            category: ApprovalCategory::PolicyChange,
            risk: ApprovalRisk::High,
            title: "Review automatic delegation policy exception".into(),
            summary: format!(
                "Blocked in thread {session}. Review the original request before retrying. Prompt SHA-256 {fingerprint}"
            ),
            requested_by: "auto_delegate".into(),
        }
    }

    fn enqueue(
        &self,
        new: NewApproval,
        now_ms: i64,
        reuse: Reuse,
    ) -> Result<ApprovalRecord, ApprovalError> {
        let _guard = self.write_lock()?;
        let mut items = self.load()?;
        runtime::sweep_expired(&mut items, now_ms);
        if !matches!(reuse, Reuse::Never)
            && let Some(existing) = items.iter().rev().find(|r| {
                r.requested_by == new.requested_by
                    && r.summary == new.summary
                    && (r.is_open() && r.decided.is_none()
                        || matches!(reuse, Reuse::NotificationRetry) && r.decided.is_some())
            })
        {
            return Ok(existing.clone());
        }
        let record = Self::new_record(&items, new, RequestBinding::default(), now_ms)?;
        self.save_new(items, record)
    }

    // Reused requests return before this point. Never notify on a failed write.
    fn save_new(&self, mut items: Vec<ApprovalRecord>, record: ApprovalRecord)
        -> Result<ApprovalRecord, ApprovalError>
    {
        items.push(record.clone());
        self.save(items)?;
        if record.binding.kind == fw_contract::payload::RuntimeRequestKind::Approval
            && matches!(record.risk, ApprovalRisk::High | ApprovalRisk::Critical)
            && let Some(push) = self.push.upgrade()
        {
            push.alert(crate::push_notify::Severity::Approval);
        }
        Ok(record)
    }

    // Validated record with fresh id and revision; callers hold the write lock.
    fn new_record(
        items: &[ApprovalRecord],
        new: NewApproval,
        binding: RequestBinding,
        now_ms: i64,
    ) -> Result<ApprovalRecord, ApprovalError> {
        validate_new_fields(&new.title, &new.summary, &new.requested_by)?;
        if now_ms < 0 {
            return Err(ApprovalError::InvalidInput("invalid_timestamp"));
        }
        if !binding.is_valid() {
            return Err(ApprovalError::InvalidInput("invalid_binding"));
        }
        let open = items.iter().filter(|r| r.decided.is_none() && r.is_open());
        if open.count() >= MAX_PENDING_APPROVALS {
            return Err(ApprovalError::QueueFull);
        }
        Ok(ApprovalRecord {
            id: format!("{APPROVAL_ID_PREFIX}{}", nonce().map_err(unavailable)?),
            revision: nonce().map_err(unavailable)?,
            category: new.category,
            risk: new.risk,
            title: new.title,
            summary: new.summary,
            requested_by: new.requested_by,
            requested_at_ms: now_ms,
            decided: None,
            binding,
            cancelled: None,
            consumed_at_ms: None,
        })
    }

    /// Decide a pending request exactly once. Replaying the same attempt returns
    /// the recorded outcome; any other attempt on a decided request is a conflict.
    pub fn decide_approval(
        &self,
        id: &str,
        input: &DecisionInput,
        now_ms: i64,
    ) -> Result<ApprovalRecord, ApprovalError> {
        validate_decision(input)?;
        let _guard = self.write_lock()?;
        let mut items = self.load()?;
        if runtime::sweep_expired(&mut items, now_ms) {
            self.save(items.clone())?;
        }
        let index = items
            .iter()
            .position(|r| r.id == id)
            .ok_or(ApprovalError::NotFound)?;
        let record = &mut items[index];
        if let Some(done) = &record.decided {
            let replay = done.attempt_id == input.attempt_id
                && done.decision == input.decision
                && record.revision == input.revision
                && done.actor == input.actor
                && done.note == input.note
                && done.response == input.response
                && input
                    .action_sha256
                    .as_ref()
                    .is_none_or(|sha| record.binding.action_sha256.as_ref() == Some(sha));
            return replay
                .then(|| record.clone())
                .ok_or(ApprovalError::AlreadyDecided);
        }
        record.closed_error()?;
        if record.revision != input.revision {
            let current_revision = record.revision.clone();
            return Err(ApprovalError::Stale { current_revision });
        }
        if input
            .action_sha256
            .as_ref()
            .is_some_and(|sha| record.binding.action_sha256.as_ref() != Some(sha))
        {
            return Err(ApprovalError::FingerprintMismatch("action_sha256"));
        }
        record.decided = Some(DecisionRecord {
            decision: input.decision,
            attempt_id: input.attempt_id.clone(),
            actor: input.actor.clone(),
            note: input.note.clone(),
            decided_at_ms: now_ms,
            response: input.response.clone(),
        });
        let decided = record.clone();
        items[index..].rotate_left(1);
        self.save(items)?;
        Ok(decided)
    }
}

#[cfg(test)]
#[path = "approval_inbox_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "approval_inbox_runtime_tests.rs"]
mod runtime_tests;
