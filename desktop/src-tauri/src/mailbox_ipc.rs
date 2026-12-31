//! Tauri IPC bridge for the unified cross-provider thread mailbox (`/v1/messages`,
//! `/v1/messages/{id}/ack`) and T3 thread directory (`/v1/integrations/t3/threads`).
//!
//! Validates all path segments, addresses, and query parameters locally before opening
//! a loopback socket. Preserves structured HTTP status + allowlisted error codes, and
//! returns the daemon's scrubbed `refused` receipt on HTTP 409 `claude_ml_context_excluded`.

use serde_json::{json, Value};

use crate::daemon_client::{
    encode_json_body, exchange_and_parse_reply, request_object_client_with, valid_resource_id,
    DaemonClientError, DaemonErrorCode, DaemonNextAction, LocalApi, API_SCHEMA_VERSION,
};

const MESSAGES_ROUTE: &str = "/v1/messages";
const T3_THREADS_ROUTE: &str = "/v1/integrations/t3/threads";
const T3_PAGE_MESSAGES: usize = 20;
const MAX_T3_THREAD_ID_BYTES: usize = 256;
const MAX_T3_MESSAGE_ID_BYTES: usize = 1024;
const CLAUDE_ML_EXCLUDED_CODE: &str = "claude_ml_context_excluded";
const MAX_ADDRESS_BYTES: usize = 128;
const MAX_POLL_LIMIT: usize = 200;
const MAX_MESSAGE_HTTP_BODY_BYTES: usize = 16 * 1024;
const HTTP_OK: u16 = 200;
const HTTP_CREATED: u16 = 201;
const HTTP_UNAUTHORIZED: u16 = 401;
const HTTP_CONFLICT: u16 = 409;

/// Allowlisted daemon `error.code` values for mailbox and T3 directory routes.
pub(crate) fn allowlisted_code(
    raw: &str,
) -> Option<(&'static str, DaemonNextAction, &'static str)> {
    use DaemonNextAction::{CheckStatus, Configure, Wait};
    let known = match raw {
        CLAUDE_ML_EXCLUDED_CODE => (
            CLAUDE_ML_EXCLUDED_CODE,
            Configure,
            "Delivery refused: ML-tainted context cannot be sent to a Claude-bound or unverified recipient.",
        ),
        "bot_loop_blocked" => (
            "bot_loop_blocked",
            Wait,
            "Mailbox bot-loop protection blocked this message. Wait before retrying.",
        ),
        "recipient_queue_full" => (
            "recipient_queue_full",
            Wait,
            "The recipient mailbox queue is full. Wait for acknowledgements before sending again.",
        ),
        "message_not_found" => (
            "message_not_found",
            CheckStatus,
            "That mailbox message was not found.",
        ),
        "message_refused" => (
            "message_refused",
            Configure,
            "Refused mailbox messages cannot be acknowledged.",
        ),
        "send_forbidden" => (
            "send_forbidden",
            Configure,
            "The daemon refused sending this message due to caller identity or ML policy.",
        ),
        "poll_forbidden" => (
            "poll_forbidden",
            Configure,
            "The daemon refused polling this mailbox view.",
        ),
        "ack_forbidden" => (
            "ack_forbidden",
            Configure,
            "The daemon refused acknowledging this mailbox message.",
        ),
        "sender_spoofing_forbidden" => (
            "sender_spoofing_forbidden",
            Configure,
            "Sender identity does not match the authenticated caller.",
        ),
        "bearer_required" => (
            "bearer_required",
            Configure,
            "Local bearer authentication is required for this mailbox action.",
        ),
        "unknown_sender_identity" => (
            "unknown_sender_identity",
            Configure,
            "Caller sender identity is not recognized by the daemon.",
        ),
        "mailbox_unavailable" => (
            "mailbox_unavailable",
            CheckStatus,
            "The daemon mailbox service is unavailable.",
        ),
        "invalid_to" => ("invalid_to", Configure, "The recipient address is invalid."),
        "invalid_subject" => ("invalid_subject", Configure, "The message subject is invalid."),
        "invalid_body" => ("invalid_body", Configure, "The message body is invalid."),
        "invalid_refs" => ("invalid_refs", Configure, "One or more message references are invalid."),
        "invalid_reply_to" => ("invalid_reply_to", Configure, "The reply_to message ID is invalid."),
        "invalid_dedupe_key" => ("invalid_dedupe_key", Configure, "The deduplication key is invalid."),
        "invalid_since" => ("invalid_since", Configure, "The sequence cursor is invalid."),
        "invalid_limit" => ("invalid_limit", Configure, "The page limit is invalid."),
        "invalid_include_refused" => (
            "invalid_include_refused",
            Configure,
            "The include_refused flag is invalid.",
        ),
        "invalid_query" => ("invalid_query", Configure, "The query string is invalid."),
        "duplicate_query_parameter" => (
            "duplicate_query_parameter",
            Configure,
            "Duplicate query parameters are not allowed.",
        ),
        "invalid_caller_run_id" => (
            "invalid_caller_run_id",
            Configure,
            "The caller run identifier is invalid.",
        ),
        _ => return None,
    };
    Some(known)
}

/// Validate a mailbox address matching `fw_contract::mailbox::is_valid_address`.
pub(crate) fn valid_mailbox_address(addr: &str) -> bool {
    if addr.is_empty()
        || addr.len() > MAX_ADDRESS_BYTES
        || addr == "."
        || addr.contains("..")
        || addr.contains('%')
    {
        return false;
    }
    addr.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && addr
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
}

fn encode_address_query(addr: &str) -> String {
    addr.replace(':', "%3A")
}

/// `GET /v1/messages` with optional `to`, `since`, `limit`, `include_refused`.
pub fn list_messages(
    api: &LocalApi,
    to: Option<&str>,
    since: Option<u64>,
    limit: Option<usize>,
    include_refused: Option<bool>,
) -> Result<Value, DaemonClientError> {
    let mut params: Vec<String> = Vec::new();
    if let Some(target) = to {
        if !valid_mailbox_address(target) {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        params.push(format!("to={}", encode_address_query(target)));
    }
    if let Some(seq) = since {
        params.push(format!("since={seq}"));
    }
    if let Some(lim) = limit {
        if !(1..=MAX_POLL_LIMIT).contains(&lim) {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        params.push(format!("limit={lim}"));
    }
    if let Some(flag) = include_refused {
        params.push(format!("include_refused={}", if flag { "true" } else { "false" }));
    }
    let path = if params.is_empty() {
        MESSAGES_ROUTE.to_owned()
    } else {
        format!("{MESSAGES_ROUTE}?{}", params.join("&"))
    };
    let reply = request_object_client_with(api, "GET", &path, None, true)?;
    if !reply.get("messages").is_some_and(Value::is_array) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// `POST /v1/messages`: returns `{ refused: false, status, message, deduplicated, schema_version }`
/// on 200/201, or `{ refused: true, status: 409, error, receipt, schema_version }` when the
/// daemon refuses delivery with HTTP 409 `claude_ml_context_excluded`.
pub fn send_message(api: &LocalApi, payload: &Value) -> Result<Value, DaemonClientError> {
    let obj = payload
        .as_object()
        .ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    match obj.get("to").and_then(Value::as_str) {
        Some(to) if valid_mailbox_address(to) => {}
        _ => return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    }
    if !obj.get("subject").is_some_and(Value::is_string)
        || !obj.get("body").is_some_and(Value::is_string)
    {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let body = encode_json_body(payload)?;
    if body.len() > MAX_MESSAGE_HTTP_BODY_BYTES {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let (status, raw_body) = exchange_and_parse_reply(api, "POST", MESSAGES_ROUTE, Some(&body))?;
    if status == HTTP_UNAUTHORIZED {
        return Err(DaemonClientError::from_http_error(status, &raw_body));
    }
    if status == HTTP_CONFLICT {
        if let Ok(Value::Object(mut parsed)) = serde_json::from_slice::<Value>(&raw_body) {
            let code = parsed
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_str);
            let schema_ok =
                parsed.get("schema_version").and_then(Value::as_u64) == Some(API_SCHEMA_VERSION);
            if code == Some(CLAUDE_ML_EXCLUDED_CODE) && schema_ok {
                if let Some(receipt) = parsed.remove("receipt").filter(Value::is_object) {
                    return Ok(json!({
                        "refused": true,
                        "status": HTTP_CONFLICT,
                        "schema_version": API_SCHEMA_VERSION,
                        "error": { "code": CLAUDE_ML_EXCLUDED_CODE },
                        "receipt": receipt,
                    }));
                }
            }
        }
        return Err(DaemonClientError::from_http_error(status, &raw_body));
    }
    if !matches!(status, HTTP_OK | HTTP_CREATED) {
        return Err(DaemonClientError::from_http_error(status, &raw_body));
    }
    let Value::Object(mut parsed) = serde_json::from_slice::<Value>(&raw_body)
        .map_err(|_| DaemonClientError::new(DaemonErrorCode::MalformedResponse))?
    else {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    };
    if parsed.get("schema_version").and_then(Value::as_u64) != Some(API_SCHEMA_VERSION) {
        return Err(DaemonClientError::new(DaemonErrorCode::SchemaMismatch));
    }
    if !parsed.get("message").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    parsed.insert("refused".to_owned(), Value::Bool(false));
    parsed.insert("status".to_owned(), json!(status));
    Ok(Value::Object(parsed))
}

/// `POST /v1/messages/{id}/ack`
pub fn ack_message(api: &LocalApi, id: &str) -> Result<Value, DaemonClientError> {
    if !valid_resource_id(id) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let path = format!("{MESSAGES_ROUTE}/{id}/ack");
    let reply = request_object_client_with(api, "POST", &path, Some(b"{}"), true)?;
    if !reply.get("message").is_some_and(Value::is_object) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// `GET /v1/integrations/t3/threads` (unstamped `{ threads, next_offset }`).
pub fn list_t3_threads(api: &LocalApi, offset: Option<u64>) -> Result<Value, DaemonClientError> {
    let path = match offset {
        Some(n) => format!("{T3_THREADS_ROUTE}?offset={n}"),
        None => T3_THREADS_ROUTE.to_owned(),
    };
    let reply = request_object_client_with(api, "GET", &path, None, false)?;
    if !reply.get("threads").is_some_and(Value::is_array) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

/// `GET /v1/integrations/t3/threads/{id}`: the newest messages, or the ones before `before`.
pub fn get_t3_thread(api: &LocalApi, id: &str, before: Option<&str>) -> Result<Value, DaemonClientError> {
    if !valid_t3_id(id, MAX_T3_THREAD_ID_BYTES) || before.is_some_and(|b| !valid_t3_id(b, MAX_T3_MESSAGE_ID_BYTES)) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let mut path = format!("{T3_THREADS_ROUTE}/{}?limit={T3_PAGE_MESSAGES}", encode_t3_id(id));
    if let Some(before) = before {
        path.push_str("&before_id=");
        path.push_str(&encode_t3_id(before));
    }
    let reply = request_object_client_with(api, "GET", &path, None, false)?;
    if !reply.get("messages").is_some_and(Value::is_array) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

// The daemon validates IDs in full. This keeps an ID from changing the request path.
fn valid_t3_id(id: &str, max_bytes: usize) -> bool {
    id.len() <= max_bytes
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && !id.contains("..")
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b":_.-%".contains(&b))
}

pub(crate) fn encode_t3_id(id: &str) -> String {
    id.replace('%', "%25").replace(':', "%3A")
}

#[tauri::command]
pub async fn daemon_get_t3_thread(id: String, before: Option<String>) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| get_t3_thread(api, &id, before.as_deref())).await
}

#[tauri::command]
pub async fn daemon_list_messages(
    to: Option<String>,
    since: Option<u64>,
    limit: Option<usize>,
    include_refused: Option<bool>,
) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| {
        list_messages(api, to.as_deref(), since, limit, include_refused)
    })
    .await
}

#[tauri::command]
pub async fn daemon_send_message(payload: Value) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| send_message(api, &payload)).await
}

#[tauri::command]
pub async fn daemon_ack_message(id: String) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| ack_message(api, &id)).await
}

#[tauri::command]
pub async fn daemon_list_t3_threads(offset: Option<u64>) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| list_t3_threads(api, offset)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon_client::test_support::{serve_once, unused_port};
    use crate::daemon_client::validate_local_api;

    const TOKEN: &str = "SECRETtokenVALUE0123456789abcdefghijklmnop";

    fn api(port: u16) -> LocalApi {
        validate_local_api(&json!({"token": TOKEN, "http_port": port}))
            .unwrap()
            .unwrap()
    }

    fn http_reply(status: &str, body: &str) -> &'static str {
        Box::leak(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        )
    }

    #[test]
    fn validates_mailbox_addresses_and_rejects_injection() {
        for ok in ["orbis:main-console", "t3:mcp:1.2", "delegate:run_1", "main-console", "_x"] {
            assert!(valid_mailbox_address(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "orbis:a..b",
            "orbis:a/b",
            "orbis:a%3Ab",
            "orbis:a\r\nX: 1",
            "orbis:a b",
            "-leading-dash",
            &"a".repeat(129),
        ] {
            assert!(!valid_mailbox_address(bad), "{bad}");
        }
    }

    #[test]
    fn proxies_list_send_ack_and_t3_threads() {
        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"messages":[],"latest_sequence":0,"discarded_through":0,"next_since":0,"has_more":false}"#,
        ));
        let page = list_messages(&api(port), Some("t3:mcp:1"), Some(5), Some(50), Some(true)).unwrap();
        assert_eq!(page["next_since"], 0);
        assert!(h
            .join()
            .unwrap()
            .starts_with("GET /v1/messages?to=t3%3Amcp%3A1&since=5&limit=50&include_refused=true HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "201 Created",
            r#"{"schema_version":1,"deduplicated":false,"message":{"id":"msg_1","seq":1,"to":"orbis:main-console"}}"#,
        ));
        let sent = send_message(
            &api(port),
            &json!({"to":"orbis:main-console","kind":"note","urgency":"queue","subject":"Hi","body":"Body"}),
        )
        .unwrap();
        assert_eq!(sent["refused"], false);
        assert_eq!(sent["status"], 201);
        assert_eq!(sent["message"]["id"], "msg_1");
        assert!(h.join().unwrap().starts_with("POST /v1/messages HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"already_acked":false,"message":{"id":"msg_1","state":"acked"}}"#,
        ));
        let acked = ack_message(&api(port), "msg_1").unwrap();
        assert_eq!(acked["message"]["state"], "acked");
        assert!(h.join().unwrap().starts_with("POST /v1/messages/msg_1/ack HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"threads":[{"id":"t1","title":"T1","provider":"codex","model":"gpt-6.3-astra"}],"next_offset":null}"#,
        ));
        let t3 = list_t3_threads(&api(port), Some(10)).unwrap();
        assert_eq!(t3["threads"][0]["id"], "t1");
        assert!(h
            .join()
            .unwrap()
            .starts_with("GET /v1/integrations/t3/threads?offset=10 HTTP/1.1\r\n"));
    }

    #[test]
    fn reads_one_t3_thread_page_and_rejects_ids_that_change_the_path() {
        let (port, h) = serve_once(http_reply("200 OK", r#"{"messages":[],"next_before_id":null}"#));
        let page = get_t3_thread(&api(port), "mcp:launch:a%3A1", Some("msg:2")).unwrap();
        assert!(page["next_before_id"].is_null());
        assert!(h.join().unwrap().starts_with(
            "GET /v1/integrations/t3/threads/mcp%3Alaunch%3Aa%253A1?limit=20&before_id=msg%3A2 HTTP/1.1\r\n"
        ));
        let api = api(unused_port());
        for bad in ["", "../x", "a/b", "a?b=1", "a&b", "a b", "a..b", &"a".repeat(257)] {
            assert_eq!(get_t3_thread(&api, bad, None).unwrap_err().code, DaemonErrorCode::InvalidInput, "{bad}");
        }
        assert!(get_t3_thread(&api, "a", Some("b&limit=1")).is_err());
    }

    #[test]
    fn returns_scrubbed_receipt_on_409_claude_ml_context_excluded_and_preserves_other_errors() {
        let refused_body = concat!(
            r#"{"schema_version":1,"error":{"code":"claude_ml_context_excluded","message":"raw secret"},"#,
            r#""receipt":{"id":"rcpt_1","state":"refused","refusal_reason":"claude_ml_context_excluded"}}"#
        );
        let (port, h) = serve_once(http_reply("409 Conflict", refused_body));
        let out = send_message(
            &api(port),
            &json!({"to":"t3:claude","kind":"note","subject":"s","body":"b","ml_tainted":true}),
        )
        .unwrap();
        h.join().unwrap();
        assert_eq!(out["refused"], true);
        assert_eq!(out["status"], 409);
        assert_eq!(out["error"]["code"], "claude_ml_context_excluded");
        assert_eq!(out["receipt"]["id"], "rcpt_1");
        assert!(out["error"].get("message").is_none());

        for (status_line, status, code) in [
            ("413 Payload Too Large", 413, "payload_too_large"),
            ("403 Forbidden", 403, "send_forbidden"),
            ("429 Too Many Requests", 429, "bot_loop_blocked"),
            ("409 Conflict", 409, "message_refused"),
        ] {
            let body = json!({"schema_version":1,"error":{"code":code,"message":"private"}}).to_string();
            let (port, h) = serve_once(http_reply(status_line, &body));
            let err = send_message(
                &api(port),
                &json!({"to":"orbis:main-console","kind":"note","subject":"s","body":"b"}),
            )
            .unwrap_err();
            h.join().unwrap();
            assert_eq!(err.http_status, Some(status));
            assert_eq!(err.daemon_code, Some(code));
            assert!(!serde_json::to_string(&err).unwrap().contains("private"));
        }
    }

    #[test]
    fn rejects_bad_inputs_before_connecting() {
        let api = api(unused_port());
        assert_eq!(
            list_messages(&api, Some("../x"), None, None, None).unwrap_err().code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            list_messages(&api, None, None, Some(0), None).unwrap_err().code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            list_messages(&api, None, None, Some(201), None).unwrap_err().code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            ack_message(&api, "../x").unwrap_err().code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            ack_message(&api, "msg\r\nX").unwrap_err().code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            send_message(&api, &json!({"to":"../x","subject":"s","body":"b"})).unwrap_err().code,
            DaemonErrorCode::InvalidInput
        );
    }
}
