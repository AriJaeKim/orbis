//! `/v1/runtime-requests` handlers: durable `waiting_for_input` requests bound to a
//! thread, prompt or run. Decisions still go through `/v1/approvals/{id}/decide`.
use super::routes::{map_error, preflight};
use super::runtime::RuntimeFilter;
use super::*;
use fw_contract::payload::{RuntimeRequestCancel, RuntimeRequestInput};
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};

pub const MAX_RUNTIME_REQUEST_BODY_BYTES: usize = 8 * 1024;
const HTTP_CREATED: u16 = 201;
const COLLECTION_METHODS: &str = "GET, HEAD, POST";
const STATE_ALL: &str = "all";
/// How the ID of a T3 card starts.
pub(crate) const T3_CARD_ID_PREFIX: &str = "t3r-";
/// How T3 request IDs and T3 card IDs start.
const T3_REQUEST_PREFIXES: [&str; 2] = ["runtime-request:", T3_CARD_ID_PREFIX];

/// A state change on one runtime request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeRequestAction {
    Cancel,
    Consume,
}

fn record_response(status: u16, record: &ApprovalRecord, now_ms: i64) -> Response {
    let decided = record.decided.as_ref();
    json_response(
        status,
        &json!({
            "schema_version": SCHEMA_VERSION, "ok": true,
            "request": record.to_wire_at(now_ms),
            "decision": decided.map(|d| d.decision),
            "response": decided.and_then(|d| d.response.clone()),
        }),
    )
}

fn parse_body<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(HTTP_BAD_REQUEST, "empty_body"));
    }
    if body.len() > MAX_RUNTIME_REQUEST_BODY_BYTES {
        return Err(error(HTTP_PAYLOAD_TOO_LARGE, "payload_too_large"));
    }
    let value = parse_strict(body, limits(MAX_RUNTIME_REQUEST_BODY_BYTES))
        .map_err(|_| error(HTTP_BAD_REQUEST, "invalid_json"))?;
    if !value.is_object() {
        return Err(error(HTTP_BAD_REQUEST, "invalid_payload"));
    }
    serde_json::from_value(value).map_err(|_| error(HTTP_BAD_REQUEST, "invalid_payload"))
}

fn parse_filter(query: Option<&str>) -> Result<RuntimeFilter, &'static str> {
    let mut filter = RuntimeFilter::default();
    let mut state = None;
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, value) = pair.split_once('=').ok_or("invalid_query")?;
        if !valid_field(value) || value.contains('%') {
            return Err("invalid_query");
        }
        let slot = match key {
            "thread_id" => &mut filter.thread_id,
            "prompt_id" => &mut filter.prompt_id,
            "run_id" => &mut filter.run_id,
            "state" => &mut state,
            _ => return Err("unknown_query_parameter"),
        };
        if slot.replace(value.to_owned()).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    filter.all_states = match state.as_deref() {
        None | Some(runtime::STATE_WAITING) => false,
        Some(STATE_ALL) => true,
        Some(_) => return Err("invalid_state"),
    };
    Ok(filter)
}

fn parse_new(
    input: RuntimeRequestInput,
    now_ms: i64,
) -> Result<(NewApproval, RequestBinding), ApprovalError> {
    let category = serde_json::from_value(json!(input.category))
        .map_err(|_| ApprovalError::InvalidInput("invalid_category"))?;
    let risk = serde_json::from_value(json!(input.risk))
        .map_err(|_| ApprovalError::InvalidInput("invalid_risk"))?;
    let expires_at_ms = match input.ttl_seconds {
        None => None,
        Some(ttl) if (1..=runtime::MAX_RUNTIME_REQUEST_TTL_SECONDS).contains(&ttl) => {
            let ttl_ms = i64::try_from(ttl).map_or(i64::MAX, |s| s * runtime::MILLIS_PER_SECOND);
            Some(now_ms.saturating_add(ttl_ms))
        }
        Some(_) => return Err(ApprovalError::InvalidInput("invalid_ttl_seconds")),
    };
    // T3 owns its requests. A copy here could be mistaken for one that T3 is waiting on.
    if [Some(&input.requested_by), input.thread_id.as_ref(), input.prompt_id.as_ref(), input.run_id.as_ref()]
        .into_iter().flatten().any(|id| T3_REQUEST_PREFIXES.iter().any(|prefix| id.starts_with(prefix)))
    {
        return Err(ApprovalError::InvalidInput("t3_request_not_allowed"));
    }
    let binding = RequestBinding {
        kind: input.kind,
        thread_id: input.thread_id,
        prompt_id: input.prompt_id,
        run_id: input.run_id,
        action_sha256: input.action_sha256,
        expires_at_ms,
    };
    if [&binding.thread_id, &binding.prompt_id, &binding.run_id]
        .iter()
        .all(|id| id.is_none())
    {
        return Err(ApprovalError::InvalidInput("missing_scope"));
    }
    let new = NewApproval {
        category,
        risk,
        title: input.title,
        summary: input.summary,
        requested_by: input.requested_by,
    };
    Ok((new, binding))
}

/// Handle `GET` / `HEAD` / `POST /v1/runtime-requests` after auth preflight.
/// GET filters by `thread_id`, `prompt_id`, `run_id` and `state=all`.
pub fn respond_runtime_requests(
    method: &str,
    query: Option<&str>,
    body: &[u8],
    store: Option<&ApprovalInboxStore>,
    now_ms: i64,
) -> Response {
    let read = matches!(method, "GET" | "HEAD");
    let post_query = (method == "POST").then_some(query).flatten();
    if let Some(resp) = preflight(read || method == "POST", COLLECTION_METHODS, post_query) {
        return resp;
    }
    let Some(store) = store else {
        return error(HTTP_UNAVAILABLE, "endpoint_unavailable");
    };
    if read {
        let filter = match parse_filter(query) {
            Ok(filter) => filter,
            Err(code) => return error(HTTP_BAD_REQUEST, code),
        };
        return match store.list_runtime_requests(&filter, now_ms) {
            Ok(items) => json_response(
                HTTP_OK,
                &json!({
                    "schema_version": SCHEMA_VERSION, "ok": true, "count": items.len(),
                    "requests": items.iter().map(|r| r.to_wire_at(now_ms)).collect::<Vec<_>>(),
                }),
            ),
            Err(err) => map_error(&err, ""),
        };
    }
    let input = match parse_body::<RuntimeRequestInput>(body) {
        Ok(input) => input,
        Err(resp) => return resp,
    };
    match parse_new(input, now_ms)
        .and_then(|(new, binding)| store.create_runtime_request(new, binding, now_ms))
    {
        Ok(record) => record_response(HTTP_CREATED, &record, now_ms),
        Err(err) => map_error(&err, ""),
    }
}

/// Handle `POST /v1/runtime-requests/{id}/cancel|consume` after auth preflight.
pub fn respond_runtime_request_action(
    method: &str,
    query: Option<&str>,
    id: &str,
    action: RuntimeRequestAction,
    body: &[u8],
    store: Option<&ApprovalInboxStore>,
    now_ms: i64,
) -> Response {
    if let Some(resp) = preflight(method == "POST", DECIDE_METHODS, query) {
        return resp;
    }
    if !valid_id(id) {
        return error(HTTP_BAD_REQUEST, "invalid_approval_id");
    }
    let Some(store) = store else {
        return error(HTTP_UNAVAILABLE, "endpoint_unavailable");
    };
    let result = match action {
        RuntimeRequestAction::Cancel => match parse_body::<RuntimeRequestCancel>(body) {
            Ok(input) => store.cancel_request(id, &input.reason, now_ms),
            Err(resp) => return resp,
        },
        RuntimeRequestAction::Consume => match parse_body::<ConsumeInput>(body) {
            Ok(input) => store.consume_approval(id, &input, now_ms),
            Err(resp) => return resp,
        },
    };
    match result {
        Ok(record) => record_response(HTTP_OK, &record, now_ms),
        Err(err) => map_error(&err, ""),
    }
}
