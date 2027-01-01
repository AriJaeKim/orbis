use super::store::{StoredLessonRecord, mutate_json_store, resolve_write_store_path};
use super::validation::{
    default_tier_for_state, derive_title_from_claim, non_empty_note, sanitize_multiline,
    sanitize_single_line, validate_id,
};
use super::*;
use fw_core::json::{Limits, parse_strict};
use fw_core::lesson_dedup::{find_duplicate, shares_node};
use fw_core::simhash::simhash64;
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::Path;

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
    if [&claim, &category, &op, &title]
        .iter()
        .any(|text| !fw_core::coach_sqlite::lesson_text_allowed(text))
    {
        return Err(CoachWriteError::InvalidInput(
            "lesson_text_policy_violation",
        ));
    }
    let mut nodes = Vec::with_capacity(req.nodes.len().min(MAX_NODES));
    for raw_node in req.nodes.iter().take(MAX_NODES) {
        let cleaned = sanitize_single_line(raw_node, MAX_NODE_CHARS);
        if !cleaned.is_empty() && !nodes.contains(&cleaned) {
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
        if store.records.len() + store.pending_l2.len() >= MAX_STORED_LESSONS {
            return Err(CoachWriteError::StoreLimitReached);
        }
        let cand_hash = simhash64(&claim);
        // Backfill only in-scope records, under the same lock as ID allocation.
        // A refused proposal never writes even these metadata changes.
        let records = store.records.iter_mut().filter_map(|r| {
            let same = r.category.eq_ignore_ascii_case(&category);
            if matches!(r.state.as_str(), "rejected" | "retired" | "rolled_back")
                || !(same || shares_node(&nodes, &r.nodes))
            {
                return None;
            }
            let hash = r
                .extra
                .get("simhash64")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| {
                    let hash = simhash64(&r.claim);
                    r.extra.insert("simhash64".into(), hash.into());
                    hash
                });
            Some((r.id.as_str(), r.claim.as_str(), hash, same))
        });
        let pending = store.pending_l2.iter().filter_map(|r| {
            let same = r.category.eq_ignore_ascii_case(&category);
            (same || shares_node(&nodes, &r.nodes))
                .then(|| (r.id.as_str(), r.claim.as_str(), simhash64(&r.claim), same))
        });
        if find_duplicate(&claim, cand_hash, records.chain(pending)).is_some() {
            return Err(CoachWriteError::DuplicateLesson);
        }

        let next_seq = store
            .seq
            .checked_add(1)
            .ok_or(CoachWriteError::StoreLimitReached)?;
        let id = next_lesson_id(&store.records, &store.pending_l2)?;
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
            extra: Map::from_iter([("simhash64".into(), cand_hash.into())]),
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
    let lesson_id = validate_id(&req.lesson_id)
        .map_err(|_| CoachWriteError::InvalidInput("invalid_lesson_id"))?;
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
            // A standalone JSON verifier cannot promote a restricted tier or
            // reserved target by supplying a different tier in the verdict.
            if (activate || requested_tier.is_some())
                && (!matches!(record.tier.as_str(), "unknown" | "L3")
                    || record.nodes.iter().any(|node| {
                        node.eq_ignore_ascii_case("owner")
                            || node.eq_ignore_ascii_case("l2-approval")
                    }))
            {
                return Err(CoachWriteError::InvalidStateTransition);
            }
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
    let val =
        parse_strict(body, limits).map_err(|_| CoachWriteError::InvalidInput("invalid_json"))?;
    serde_json::from_value(val).map_err(|_| CoachWriteError::InvalidInput("invalid_payload"))
}

fn validate_actor(raw: &str, err_code: &'static str) -> Result<String, CoachWriteError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || super::validation::reserved_actor(trimmed)
        || trimmed.chars().count() > MAX_ACTOR_CHARS
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoachWriteError::InvalidInput(err_code));
    }
    Ok(trimmed.to_owned())
}

fn next_lesson_id(
    records: &[StoredLessonRecord],
    pending_l2: &[CoachLessonView],
) -> Result<String, CoachWriteError> {
    let next = records
        .iter()
        .map(|r| &r.id)
        .chain(pending_l2.iter().map(|r| &r.id))
        .filter_map(|id| id.strip_prefix('L')?.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(CoachWriteError::StoreLimitReached)?;
    Ok(format!("L{next:06}"))
}
