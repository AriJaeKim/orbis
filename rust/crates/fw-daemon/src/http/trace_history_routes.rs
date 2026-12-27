//! Authenticated reads and controls for the persisted trace history.
#![forbid(unsafe_code)]

use std::{collections::BTreeMap, path::Path};

use fw_contract::trace_history::{
    TraceDeletedResponse, TraceDetailResponse, TraceListResponse, TracePolicyResponse,
    TraceRetentionPolicy,
};
use serde::Serialize;

use super::*;
use crate::{trace_history::TraceHistory, workspace_routes::percent_decode};

pub(super) const MAX_POLICY_BODY_BYTES: usize = 1024;
const DEFAULT_ROWS: usize = 50;
const MAX_ROWS: usize = 200;
const DEFAULT_PAGE_BYTES: u64 = 64 * 1024;

pub(super) fn respond(
    res: Resource<'_>,
    head: &Head,
    web_host: Option<&WebHostConfig>,
    dir: Option<&Path>,
) -> Response {
    if matches!(res, Resource::Trace("spans")) {
        return span_snapshot(head).unwrap_or_else(|response| response);
    }
    // The handle the daemon records into, so a saved policy applies at once.
    let history = web_host
        .and_then(|web| web.prompt_trace_store.history().cloned())
        .or_else(|| dir.map(TraceHistory::shared));
    let Some(history) = history else {
        return error(503, "endpoint_unavailable");
    };
    let result = match res {
        Resource::Traces if head.method == "DELETE" => delete(head, &history),
        Resource::Traces => list(head, &history),
        Resource::Trace(id) => detail(head, &history, id),
        _ => policy(head, &history),
    };
    result.unwrap_or_else(|response| response)
}

/// Decoded query parameters. Anything unexpected is refused, so a mistyped
/// filter on a delete cannot widen it to everything.
fn query(head: &Head, allowed: &[&str]) -> Result<BTreeMap<String, String>, Response> {
    let invalid = || error(400, "invalid_query");
    let mut found = BTreeMap::new();
    for pair in head.query.unwrap_or_default().split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').ok_or_else(invalid)?;
        let value = percent_decode(value).map_err(|_| invalid())?;
        if !allowed.contains(&name)
            || value.is_empty()
            || found.insert(name.to_owned(), value).is_some()
        {
            return Err(invalid());
        }
    }
    Ok(found)
}

fn number<T: std::str::FromStr>(
    params: &BTreeMap<String, String>,
    name: &str,
) -> Result<Option<T>, Response> {
    params
        .get(name)
        .map(|value| value.parse().map_err(|_| error(400, "invalid_query")))
        .transpose()
}

fn unavailable(_: rusqlite::Error) -> Response {
    error(503, "trace_history_unavailable")
}

fn ok(body: &impl Serialize) -> Result<Response, Response> {
    let value = serde_json::to_value(body).map_err(|_| error(500, "internal_error"))?;
    Ok(json_response(200, &value))
}

// This ring belongs to the daemon process and is independent of persisted tool output.
fn span_snapshot(head: &Head) -> Result<Response, Response> {
    use fw_core::trace_context::{CAPACITY, records};
    query(head, &[])?;
    let rows = records();
    let spans: Vec<_> = rows.iter().map(|row| serde_json::json!({
        "trace_id": format!("{:032x}", row.trace_id),
        "span_id": format!("{:016x}", row.span_id),
        "parent_span_id": row.parent_span_id.map(|id| format!("{id:016x}")),
        "hop": format!("{:?}", row.hop),
        "duration_ms": row.duration_ms,
        "status": row.status,
    })).collect();
    ok(&serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "retention": {
            "capacity": CAPACITY,
            "retained_count": rows.len(),
            "oldest": rows.first().map(|row| row.finished_at),
            "newest": rows.last().map(|row| row.finished_at),
        },
        "records": spans,
    }))
}

fn list(head: &Head, history: &TraceHistory) -> Result<Response, Response> {
    let params = query(head, &["thread_id", "before_id", "limit"])?;
    let limit = number(&params, "limit")?
        .unwrap_or(DEFAULT_ROWS)
        .clamp(1, MAX_ROWS);
    let traces = history
        .list(
            params.get("thread_id").map(String::as_str),
            number(&params, "before_id")?,
            limit,
        )
        .map_err(unavailable)?;
    let next_before_id = traces
        .last()
        .filter(|_| traces.len() == limit)
        .map(|row| row.id);
    ok(&TraceListResponse {
        schema_version: SCHEMA_VERSION,
        traces,
        next_before_id,
    })
}

fn detail(head: &Head, history: &TraceHistory, id: &str) -> Result<Response, Response> {
    let params = query(head, &["offset", "limit"])?;
    let offset = number(&params, "offset")?.unwrap_or_default();
    let limit = number(&params, "limit")?.unwrap_or(DEFAULT_PAGE_BYTES);
    let missing = || error(404, "not_found");
    let id = id.parse().map_err(|_| missing())?;
    let page = history
        .detail(id, offset, limit)
        .map_err(unavailable)?
        .ok_or_else(missing)?;
    ok(&TraceDetailResponse {
        schema_version: SCHEMA_VERSION,
        page,
    })
}

fn delete(head: &Head, history: &TraceHistory) -> Result<Response, Response> {
    let params = query(head, &["thread_id"])?;
    let deleted = match params.get("thread_id") {
        Some(thread_id) => history.purge_thread(thread_id),
        None => history.delete_all(),
    }
    .map_err(unavailable)?;
    ok(&TraceDeletedResponse {
        schema_version: SCHEMA_VERSION,
        deleted: deleted as u64,
    })
}

fn policy(head: &Head, history: &TraceHistory) -> Result<Response, Response> {
    query(head, &[])?;
    let removed = if head.method == "PUT" {
        let next: TraceRetentionPolicy =
            serde_json::from_slice(head.body).map_err(|_| error(400, "invalid_request"))?;
        history.update_policy(next).map_err(unavailable)?
    } else {
        0
    };
    ok(&TracePolicyResponse {
        schema_version: SCHEMA_VERSION,
        policy: history.policy(),
        removed: removed as u64,
    })
}
