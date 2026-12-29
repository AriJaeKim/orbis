//! `/v1/approvals` HTTP handlers over [`ApprovalInboxStore`], ready for route hookup.
use super::*;
use crate::read_view::ReadView;
use fw_http_proto::{Response, SCHEMA_VERSION, error, error_with_allow, json_response};

pub(super) fn map_error(err: &ApprovalError, attempt_id: &str) -> Response {
    match err {
        ApprovalError::StoreUnavailable => error(HTTP_UNAVAILABLE, "store_unavailable"),
        ApprovalError::InvalidInput(code) => error(HTTP_BAD_REQUEST, code),
        ApprovalError::NotFound => error(HTTP_NOT_FOUND, "approval_not_found"),
        ApprovalError::AlreadyDecided => error(HTTP_CONFLICT, "already_decided"),
        ApprovalError::QueueFull => error(HTTP_TOO_MANY_REQUESTS, "approval_queue_full"),
        ApprovalError::Expired => error(HTTP_CONFLICT, "approval_expired"),
        ApprovalError::AlreadyConsumed => error(HTTP_CONFLICT, "approval_consumed"),
        ApprovalError::NotGranted => error(HTTP_CONFLICT, "approval_not_granted"),
        ApprovalError::FingerprintMismatch(field) => json_response(
            HTTP_CONFLICT,
            &json!({
                "schema_version": SCHEMA_VERSION, "ok": false, "status": "stale",
                "field": field, "error": {"code": "fingerprint_mismatch"},
            }),
        ),
        ApprovalError::Cancelled { reason } => json_response(
            HTTP_CONFLICT,
            &json!({
                "schema_version": SCHEMA_VERSION, "ok": false, "status": "cancelled",
                "reason": reason, "error": {"code": "approval_cancelled"},
            }),
        ),
        ApprovalError::Stale { current_revision } => json_response(
            HTTP_CONFLICT,
            &json!({
                "schema_version": SCHEMA_VERSION, "ok": false, "status": "stale",
                "attemptId": attempt_id, "currentRevision": current_revision,
                "error": {"code": "stale_revision"},
            }),
        ),
    }
}

// Method and query guards shared by both handlers.
pub(super) fn preflight(
    method_ok: bool,
    allow: &'static str,
    query: Option<&str>,
) -> Option<Response> {
    if !method_ok {
        return Some(error_with_allow(
            HTTP_METHOD_NOT_ALLOWED,
            "method_not_allowed",
            Some(allow),
        ));
    }
    query
        .is_some_and(|q| !q.is_empty())
        .then(|| error(HTTP_BAD_REQUEST, "unknown_query_parameter"))
}

/// Handle `GET` / `HEAD /v1/approvals` after auth preflight.
pub fn respond_approval_list(
    method: &str,
    query: Option<&str>,
    store: Option<&ApprovalInboxStore>,
) -> Response {
    if let Some(resp) = preflight(matches!(method, "GET" | "HEAD"), LIST_METHODS, None) {
        return resp;
    }
    let view = match ReadView::parse(query, &[
        "id", "revision", "category", "risk", "title", "summary", "requested_by", "requested_at", "state",
    ]) {
        Ok(view) => view,
        Err(response) => return response,
    };
    let Some(store) = store else {
        return error(HTTP_UNAVAILABLE, "endpoint_unavailable");
    };
    match store.list_pending() {
        Ok(pending) => json_response(
            HTTP_OK,
            &json!({
                "schema_version": SCHEMA_VERSION, "ok": true, "count": pending.len(),
                "pending": pending.iter().map(|record| {
                    let mut row = record.to_wire();
                    view.project(&mut row, &["id", "revision", "risk", "title", "state"], &["id", "risk", "title"]);
                    row
                }).collect::<Vec<_>>(),
            }),
        ),
        Err(err) => map_error(&err, ""),
    }
}

/// The list for a signed-in person: the native approvals unchanged, plus what T3 waits for.
pub(crate) fn respond_owner_list(
    method: &str, store: Option<&ApprovalInboxStore>, t3: &fw_contract::payload::ApprovalSection,
) -> Response {
    let mut response = respond_approval_list(method, None, store);
    if response.status == HTTP_OK {
        let Ok(mut body) = serde_json::from_slice::<Value>(&response.body) else {
            return error(HTTP_UNAVAILABLE, "store_unavailable");
        };
        body["t3"] = json!(t3);
        response.replace_json(&body);
    }
    response
}

#[test]
fn inbox_views_preserve_full_and_reject_invalid_queries() {
    let dir = crate::storage::tests::TempDir::new("inbox-views");
    let store = ApprovalInboxStore::new(dir.path().to_owned());
    let record = store.enqueue_approval(NewApproval {
        category: ApprovalCategory::ProdDeploy, risk: ApprovalRisk::High,
        title: "Deploy".into(), summary: "Review this deployment".into(), requested_by: "CI".into(),
    }, 1000).unwrap();
    let get = |q| respond_approval_list("GET", q, Some(&store));
    let full = get(None);
    assert_eq!(full.body, json_response(200, &json!({
        "schema_version":SCHEMA_VERSION, "ok":true, "count":1, "pending":[record.to_wire()]
    })).body);
    for q in ["compact=1", "summary=1", "fields=id"] {
        let res = get(Some(q));
        assert_eq!(res.status, 200);
        assert!(res.body.len() < full.body.len());
        let body: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!(body["pending"][0]["id"], record.id);
        if q == "fields=id" {
            assert_eq!(body["pending"][0], json!({"id":record.id}));
        }
    }
    for q in ["fields=", "fields=id,id", "fields=unknown", "summary=no", "compact=1&compact=1"] {
        assert_eq!(get(Some(q)).status, 400);
    }
}

/// Handle `POST /v1/approvals/{id}/decide` after auth preflight.
pub fn respond_approval_decide(
    method: &str,
    query: Option<&str>,
    id: &str,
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
    if body.is_empty() {
        return error(HTTP_BAD_REQUEST, "empty_body");
    }
    if body.len() > MAX_APPROVAL_DECIDE_BODY_BYTES {
        return error(HTTP_PAYLOAD_TOO_LARGE, "payload_too_large");
    }
    let Ok(value) = parse_strict(body, limits(MAX_APPROVAL_DECIDE_BODY_BYTES)) else {
        return error(HTTP_BAD_REQUEST, "invalid_json");
    };
    if !value.is_object() {
        return error(HTTP_BAD_REQUEST, "invalid_payload");
    }
    let Ok(input) = serde_json::from_value::<DecisionInput>(value) else {
        return error(HTTP_BAD_REQUEST, "invalid_payload");
    };
    let Some(store) = store else {
        return error(HTTP_UNAVAILABLE, "endpoint_unavailable");
    };
    match store.decide_approval(id, &input, now_ms) {
        Ok(record) => json_response(
            HTTP_OK,
            &json!({
                "schema_version": SCHEMA_VERSION, "ok": true, "status": "confirmed",
                "decision": record.decided.as_ref().map(|d| d.decision),
                "attemptId": input.attempt_id, "revision": record.revision, "id": record.id,
            }),
        ),
        Err(err) => map_error(&err, &input.attempt_id),
    }
}
