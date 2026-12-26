//! Loopback query parsing, request decoding and responses.

use super::model::deserialize_double_option;
use super::{
    CloseDispatchRequest, DISPATCH_LEDGER_ALLOW, DispatchLedgerError, DispatchLedgerStore,
    DispatchState, MAX_DISPATCH_LEDGER_BODY_BYTES, MAX_JSON_DEPTH, RENDER_BYTES_MAX,
    RENDER_BYTES_MIN, UpsertDispatchRequest, list_rows, render_markdown, validate_owner,
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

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
