//! Tauri IPC bridge for per-thread context lifecycle routes (`/v1/threads/{id}/*`).
//!
//! Proxies profile, health, bookmark, clear, restore, and dry-run evaluation calls
//! through the loopback-only, bearer-authenticated `daemon_client`. Every path segment
//! is validated before any socket opens and structured HTTP status + allowlisted daemon
//! error codes are preserved for the Desktop UI.

use serde_json::Value;

use crate::daemon_client::{
    encode_json_body, request_object_client_deadline, request_object_client_with, valid_resource_id, DaemonClientError,
    DaemonErrorCode, DaemonNextAction, LocalApi, THREADS_ROUTE,
};

const MAX_T3_KEY_INNER_BYTES: usize = 256;
const MAX_BOOKMARK_REQUEST_BYTES: usize = 64 * 1024;

/// Allowlisted daemon `error.code` values for context lifecycle routes.
pub(crate) fn allowlisted_code(
    raw: &str,
) -> Option<(&'static str, DaemonNextAction, &'static str)> {
    use DaemonNextAction::{CheckStatus, Configure, Wait};
    let known = match raw {
        "thread_archived" => ("thread_archived", CheckStatus, "This thread is archived."),
        "no_handoff_source" => ("no_handoff_source", CheckStatus, "No completed reply to restore."),
        "context_already_empty" => ("context_already_empty", CheckStatus, "Context is already empty."),
        "t3_context_queued" => ("t3_context_queued", Wait, "Fresh turn queued. Check T3 before retrying."),
        "t3_context_unconfirmed" => ("t3_context_unconfirmed", CheckStatus, "Check T3 before retrying. The turn may have started."),
        "t3_thread_not_found" => ("t3_thread_not_found", CheckStatus, "T3 thread not found."),
        "t3_state_unavailable" => ("t3_state_unavailable", CheckStatus, "T3 thread state is unavailable."),
        "t3_local_runtime_unavailable" => ("t3_local_runtime_unavailable", CheckStatus, "The local T3 runtime is unavailable."),
        "t3_thread_not_sendable" => ("t3_thread_not_sendable", CheckStatus, "T3 cannot accept a turn on this thread."),
        "t3_runtime_restricted" => ("t3_runtime_restricted", CheckStatus, "T3 blocked the requested runtime mode."),
        "t3_send_unavailable" => ("t3_send_unavailable", Wait, "T3 is unavailable. Try again later."),
        "bookmark_save_failed" => ("bookmark_save_failed", CheckStatus, "Could not save the thread bookmark."),
        "t3_offline" => ("t3_offline", CheckStatus, "T3 is offline."),
        "invalid_effective_policy" => (
            "invalid_effective_policy",
            Configure,
            "The combined context policy is invalid. Adjust or reset overrides.",
        ),
        "restore_already_in_flight" => (
            "restore_already_in_flight",
            Wait,
            "A bookmark restore is already in flight for this thread. Wait and retry.",
        ),
        "conflict" => (
            "conflict",
            CheckStatus,
            "The thread or bookmark state changed. Reload before retrying.",
        ),
        "not_found" => (
            "not_found",
            CheckStatus,
            "The requested thread or bookmark was not found.",
        ),
        "protected_context_too_large" => (
            "protected_context_too_large",
            Configure,
            "Protected context exceeds the model budget.",
        ),
        "sessions_unavailable" => (
            "sessions_unavailable",
            CheckStatus,
            "The daemon session service is unavailable.",
        ),
        "invalid_model_provider" => (
            "invalid_model_provider",
            Configure,
            "The provider and model combination is invalid.",
        ),
        "invalid_observation" => (
            "invalid_observation",
            Configure,
            "One or more lifecycle observation fields are out of range.",
        ),
        "invalid_cache_ttl" => (
            "invalid_cache_ttl",
            Configure,
            "The cache TTL value is invalid for this provider.",
        ),
        "invalid_task_profile" => (
            "invalid_task_profile",
            Configure,
            "The task profile value is invalid.",
        ),
        "invalid_cache_state" => (
            "invalid_cache_state",
            Configure,
            "The cache state value is invalid.",
        ),
        "invalid_effort" => ("invalid_effort", Configure, "The reasoning effort value is invalid."),
        "invalid_window" => (
            "invalid_window",
            Configure,
            "The effective context window value is invalid.",
        ),
        _ => return None,
    };
    Some(known)
}

/// Validate and percent-encode a thread key (`orbis:<id>`, bare `<id>`, or `t3:<id>`).
/// Only a delegated T3 child ID can contain a literal %3A. Encode it once.
pub(crate) fn encode_thread_key(raw: &str) -> Result<String, DaemonClientError> {
    if raw.is_empty()
        || raw.contains("..")
        || raw.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    if let Some(inner) = raw.strip_prefix("t3:") {
        if inner.is_empty()
            || inner.len() > MAX_T3_KEY_INNER_BYTES
            || !inner.as_bytes()[0].is_ascii_alphanumeric()
            || (inner.contains('%') && !inner.starts_with("thread:delegated-task:"))
            || !inner.replace("%3A", ":")
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'.' | b'-'))
        {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        return Ok(format!("t3%3A{}", crate::mailbox_ipc::encode_t3_id(inner)));
    }
    let bare = raw.strip_prefix("orbis:").unwrap_or(raw);
    if !valid_resource_id(bare) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    Ok(format!("orbis%3A{bare}"))
}

/// Validate a native `orbis` thread ID (accepts bare `<id>` or `orbis:<id>`, rejects `t3:*`).
pub(crate) fn validate_native_thread_id(raw: &str) -> Result<&str, DaemonClientError> {
    if raw.starts_with("t3:") {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let bare = raw.strip_prefix("orbis:").unwrap_or(raw);
    if !valid_resource_id(bare) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    Ok(bare)
}

fn encode_object_body(payload: &Value, max_bytes: usize) -> Result<Vec<u8>, DaemonClientError> {
    if !payload.is_object() {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let encoded = encode_json_body(payload)?;
    if encoded.len() > max_bytes {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    Ok(encoded)
}

/// `GET /v1/threads/{id}/profile`
pub fn get_thread_profile(api: &LocalApi, thread_key: &str) -> Result<Value, DaemonClientError> {
    let encoded = encode_thread_key(thread_key)?;
    let path = format!("{THREADS_ROUTE}/{encoded}/profile");
    request_object_client_with(api, "GET", &path, None, true).map(Value::Object)
}

/// `PATCH /v1/threads/{id}/profile`
pub fn patch_thread_profile(
    api: &LocalApi,
    thread_key: &str,
    payload: &Value,
) -> Result<Value, DaemonClientError> {
    let encoded = encode_thread_key(thread_key)?;
    let body = encode_object_body(payload, crate::daemon_client::MAX_REQUEST_BODY_BYTES)?;
    let path = format!("{THREADS_ROUTE}/{encoded}/profile");
    request_object_client_with(api, "PATCH", &path, Some(&body), true).map(Value::Object)
}

/// `GET /v1/threads/{id}/health`
pub fn get_thread_health(api: &LocalApi, thread_key: &str) -> Result<Value, DaemonClientError> {
    let encoded = encode_thread_key(thread_key)?;
    let path = format!("{THREADS_ROUTE}/{encoded}/health");
    request_object_client_with(api, "GET", &path, None, true).map(Value::Object)
}

/// `GET /v1/threads/{id}/bookmark`
pub fn get_thread_bookmark(api: &LocalApi, thread_key: &str) -> Result<Value, DaemonClientError> {
    let encoded = encode_thread_key(thread_key)?;
    let path = format!("{THREADS_ROUTE}/{encoded}/bookmark");
    request_object_client_with(api, "GET", &path, None, true).map(Value::Object)
}

/// `POST /v1/threads/{id}/bookmark`
pub fn save_thread_bookmark(
    api: &LocalApi,
    thread_key: &str,
    payload: &Value,
) -> Result<Value, DaemonClientError> {
    let encoded = encode_thread_key(thread_key)?;
    let obj = payload
        .as_object()
        .ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    match obj.get("summary").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() && !s.contains('\0') => {}
        _ => return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    }
    let body = encode_object_body(payload, MAX_BOOKMARK_REQUEST_BYTES)?;
    let path = format!("{THREADS_ROUTE}/{encoded}/bookmark");
    request_object_client_with(api, "POST", &path, Some(&body), true).map(Value::Object)
}

fn change_thread_context(api: &LocalApi, thread_key: &str, action: &str) -> Result<Value, DaemonClientError> {
    let encoded = encode_thread_key(thread_key)?;
    if !matches!(action, "clear_context" | "clear_and_restore") {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let body = encode_json_body(&serde_json::json!({ "action": action }))?;
    let path = format!("{THREADS_ROUTE}/{encoded}/context");
    // Cover local MCP session setup, delivery and cleanup for a fresh T3 turn.
    let deadline = if thread_key.starts_with("t3:") {
        std::time::Duration::from_secs(30)
    } else {
        crate::daemon_client::IO_DEADLINE
    };
    request_object_client_deadline(api, "POST", &path, Some(&body), true, deadline).map(Value::Object)
}

#[tauri::command]
pub async fn daemon_change_thread_context(
    thread_key: String,
    action: String,
) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| change_thread_context(api, &thread_key, &action)).await
}

/// `POST /v1/threads/{id}/clear`
pub fn clear_thread(
    api: &LocalApi,
    thread_id: &str,
    payload: &Value,
) -> Result<Value, DaemonClientError> {
    let native_id = validate_native_thread_id(thread_id)?;
    let obj = payload
        .as_object()
        .ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
    let valid_text = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty() && !s.contains('\0'))
    };
    if !valid_text("expected_last_message_id") || !valid_text("handoff_summary") {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let body = encode_object_body(payload, crate::daemon_client::MAX_REQUEST_BODY_BYTES)?;
    let path = format!("{THREADS_ROUTE}/{native_id}/clear");
    request_object_client_with(api, "POST", &path, Some(&body), true).map(Value::Object)
}

/// `POST /v1/threads/{id}/restore`
pub fn restore_thread_bookmark(
    api: &LocalApi,
    thread_key: &str,
    payload: Option<&Value>,
) -> Result<Value, DaemonClientError> {
    let encoded = encode_thread_key(thread_key)?;
    let empty = serde_json::json!({});
    let body = encode_object_body(
        payload.unwrap_or(&empty),
        crate::daemon_client::MAX_REQUEST_BODY_BYTES,
    )?;
    let path = format!("{THREADS_ROUTE}/{encoded}/restore");
    request_object_client_with(api, "POST", &path, Some(&body), true).map(Value::Object)
}

/// `POST /v1/threads/{id}/lifecycle/evaluate` (unstamped `ThreadLifecycleEvaluation` response).
pub fn evaluate_thread_lifecycle(
    api: &LocalApi,
    thread_key: &str,
    payload: &Value,
) -> Result<Value, DaemonClientError> {
    let encoded = encode_thread_key(thread_key)?;
    let body = encode_object_body(payload, crate::daemon_client::MAX_REQUEST_BODY_BYTES)?;
    let path = format!("{THREADS_ROUTE}/{encoded}/lifecycle/evaluate");
    let reply = request_object_client_with(api, "POST", &path, Some(&body), false)?;
    if !reply.get("decision").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty()) {
        return Err(DaemonClientError::new(DaemonErrorCode::MalformedResponse));
    }
    Ok(Value::Object(reply))
}

#[tauri::command]
pub async fn daemon_get_thread_profile(thread_key: String) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| get_thread_profile(api, &thread_key)).await
}

#[tauri::command]
pub async fn daemon_patch_thread_profile(
    thread_key: String,
    payload: Value,
) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| patch_thread_profile(api, &thread_key, &payload)).await
}

#[tauri::command]
pub async fn daemon_get_thread_health(thread_key: String) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| get_thread_health(api, &thread_key)).await
}

#[tauri::command]
pub async fn daemon_get_thread_bookmark(thread_key: String) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| get_thread_bookmark(api, &thread_key)).await
}

#[tauri::command]
pub async fn daemon_save_thread_bookmark(
    thread_key: String,
    payload: Value,
) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| save_thread_bookmark(api, &thread_key, &payload)).await
}

#[tauri::command]
pub async fn daemon_clear_thread(
    thread_id: String,
    payload: Value,
) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| clear_thread(api, &thread_id, &payload)).await
}

#[tauri::command]
pub async fn daemon_restore_thread_bookmark(
    thread_key: String,
    payload: Option<Value>,
) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| restore_thread_bookmark(api, &thread_key, payload.as_ref()))
        .await
}

#[tauri::command]
pub async fn daemon_evaluate_thread_lifecycle(
    thread_key: String,
    payload: Value,
) -> Result<Value, DaemonClientError> {
    crate::blocking_daemon(move |api| evaluate_thread_lifecycle(api, &thread_key, &payload)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon_client::test_support::{serve_once, unused_port};
    use crate::daemon_client::validate_local_api;
    use serde_json::json;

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
    fn encodes_valid_thread_keys_and_rejects_traversal_or_crlf() {
        assert_eq!(encode_thread_key("main-console").unwrap(), "orbis%3Amain-console");
        assert_eq!(encode_thread_key("orbis:thr_1").unwrap(), "orbis%3Athr_1");
        assert_eq!(encode_thread_key("t3:mcp:launch:abc.1").unwrap(), "t3%3Amcp%3Alaunch%3Aabc.1");
        assert_eq!(validate_native_thread_id("orbis:thr_1").unwrap(), "thr_1");
        assert_eq!(validate_native_thread_id("thr_1").unwrap(), "thr_1");

        for bad in [
            "",
            " ",
            "../etc",
            "orbis:a/b",
            "orbis:a\r\nX-Inject: 1",
            "orbis:CON",
            "t3:",
            "t3:..",
            "t3:a..b",
            "t3:a%3Ab",
            "t3:thread:delegated-task:a%2Fb",
            "t3:thread:delegated-task:a%253Ab",
            "t3:a/b",
            "t3:a\nb",
            "t3:_bad",
            &format!("t3:{}", "a".repeat(257)),
        ] {
            assert_eq!(encode_thread_key(bad).unwrap_err().code, DaemonErrorCode::InvalidInput, "{bad}");
        }
        assert_eq!(
            validate_native_thread_id("t3:abc").unwrap_err().code,
            DaemonErrorCode::InvalidInput
        );
    }

    #[test]
    fn context_actions_use_the_encoded_thread_key_and_reject_unknown_actions() {
        for (key, encoded, action) in [
            ("t3:mcp:1", "t3%3Amcp%3A1", "clear_and_restore"),
            ("t3:thread:delegated-task:x%3A1", "t3%3Athread%3Adelegated-task%3Ax%253A1", "clear_context"),
            ("main-console", "orbis%3Amain-console", "clear_context"),
        ] {
            let (port, h) = serve_once(http_reply("200 OK", r#"{"schema_version":1}"#));
            change_thread_context(&api(port), key, action).unwrap();
            let request = h.join().unwrap();
            assert!(request.starts_with(&format!("POST /v1/threads/{encoded}/context HTTP/1.1\r\n")));
            assert!(request.ends_with(&json!({"action": action}).to_string()));
        }
        assert_eq!(change_thread_context(&api(unused_port()), "a", "unknown").unwrap_err().code,
            DaemonErrorCode::InvalidInput);
    }

    #[test]
    fn proxies_profile_health_bookmark_clear_restore_and_evaluate() {
        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"thread_key":"orbis:main-console","overrides":{},"effective_policy":{}}"#,
        ));
        let profile = get_thread_profile(&api(port), "orbis:main-console").unwrap();
        assert_eq!(profile["thread_key"], "orbis:main-console");
        assert!(h.join().unwrap().starts_with("GET /v1/threads/orbis%3Amain-console/profile HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"thread_key":"t3:mcp:1","overrides":{"auto_compact_enabled":true},"effective_policy":{}}"#,
        ));
        patch_thread_profile(&api(port), "t3:mcp:1", &json!({"overrides":{"auto_compact_enabled":true}})).unwrap();
        assert!(h.join().unwrap().starts_with("PATCH /v1/threads/t3%3Amcp%3A1/profile HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"thread_key":"orbis:main-console","runtime":{},"warnings":[]}"#,
        ));
        get_thread_health(&api(port), "main-console").unwrap();
        assert!(h.join().unwrap().starts_with("GET /v1/threads/orbis%3Amain-console/health HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"thread_key":"orbis:main-console","bookmark":null,"restore_state":{"needs_restore":false}}"#,
        ));
        get_thread_bookmark(&api(port), "orbis:main-console").unwrap();
        assert!(h.join().unwrap().starts_with("GET /v1/threads/orbis%3Amain-console/bookmark HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"thread_key":"orbis:main-console","content_sha256":"abc","bookmark":{"thread_key":"orbis:main-console"}}"#,
        ));
        save_thread_bookmark(&api(port), "orbis:main-console", &json!({"summary":"Saved state"})).unwrap();
        assert!(h.join().unwrap().starts_with("POST /v1/threads/orbis%3Amain-console/bookmark HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"thread":{"id":"thr_1","messages":[{"id":"m2"}]}}"#,
        ));
        clear_thread(
            &api(port),
            "orbis:thr_1",
            &json!({"expected_last_message_id":"m1","handoff_summary":"Carry forward"}),
        )
        .unwrap();
        assert!(h.join().unwrap().starts_with("POST /v1/threads/thr_1/clear HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"schema_version":1,"thread_key":"orbis:thr_1","content_sha256":"abc","restore_prompt":"Resume"}"#,
        ));
        restore_thread_bookmark(&api(port), "orbis:thr_1", Some(&json!({"expected_sha256":"abc"}))).unwrap();
        assert!(h.join().unwrap().starts_with("POST /v1/threads/orbis%3Athr_1/restore HTTP/1.1\r\n"));

        let (port, h) = serve_once(http_reply(
            "200 OK",
            r#"{"decision":"compact","trigger_hit":true,"next_armed":false,"reason_codes":["threshold"]}"#,
        ));
        let eval = evaluate_thread_lifecycle(
            &api(port),
            "t3:mcp:1",
            &json!({"provider":"codex","model":"gpt-6.3-astra","context_window":200000,"current_tokens":150000}),
        )
        .unwrap();
        assert_eq!(eval["decision"], "compact");
        assert!(h
            .join()
            .unwrap()
            .starts_with("POST /v1/threads/t3%3Amcp%3A1/lifecycle/evaluate HTTP/1.1\r\n"));
    }

    #[test]
    fn preserves_structured_http_status_and_allowlisted_error_codes() {
        for (status_line, status, code) in [
            ("503 Unavailable", 503, "t3_state_unavailable"),
            ("503 Unavailable", 503, "t3_local_runtime_unavailable"),
            ("409 Conflict", 409, "t3_thread_not_sendable"),
            ("403 Forbidden", 403, "t3_runtime_restricted"),
            ("503 Unavailable", 503, "t3_send_unavailable"),
            ("503 Unavailable", 503, "bookmark_save_failed"),
            ("409 Conflict", 409, "invalid_effective_policy"),
            ("409 Conflict", 409, "restore_already_in_flight"),
            ("409 Conflict", 409, "conflict"),
            ("404 Not Found", 404, "not_found"),
            ("413 Payload Too Large", 413, "protected_context_too_large"),
            ("400 Bad Request", 400, "invalid_model_provider"),
            ("400 Bad Request", 400, "invalid_observation"),
            ("400 Bad Request", 400, "invalid_cache_ttl"),
            ("400 Bad Request", 400, "invalid_task_profile"),
            ("400 Bad Request", 400, "invalid_cache_state"),
            ("400 Bad Request", 400, "invalid_effort"),
            ("400 Bad Request", 400, "invalid_window"),
        ] {
            let body = json!({"schema_version":1,"error":{"code":code,"message":"secret /private/path"}}).to_string();
            let (port, h) = serve_once(http_reply(status_line, &body));
            let err = patch_thread_profile(&api(port), "orbis:main-console", &json!({"overrides":{}})).unwrap_err();
            h.join().unwrap();
            assert_eq!(err.code, DaemonErrorCode::HttpError);
            assert_eq!(err.http_status, Some(status));
            assert_eq!(err.daemon_code, Some(code));
            let serialized = serde_json::to_string(&err).unwrap();
            assert!(!serialized.contains("/private/path") && !serialized.contains(TOKEN));
        }

        for removed in [
            "invalid_context_window",
            "invalid_current_tokens",
            "invalid_provider",
            "invalid_model",
        ] {
            assert!(allowlisted_code(removed).is_none(), "{removed}");
        }

        let (port, h) = serve_once(http_reply("403 Forbidden", r#"{"error":{"code":"unknown_policy"}}"#));
        let err = get_thread_profile(&api(port), "orbis:main-console").unwrap_err();
        h.join().unwrap();
        assert_eq!(err.http_status, Some(403));
        assert_eq!(err.daemon_code, None);
    }

    #[test]
    fn rejects_invalid_bodies_before_connecting() {
        let api = api(unused_port());
        assert_eq!(
            save_thread_bookmark(&api, "orbis:main-console", &json!({"summary":"   "}))
                .unwrap_err()
                .code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            clear_thread(&api, "orbis:main-console", &json!({"expected_last_message_id":"","handoff_summary":"x"}))
                .unwrap_err()
                .code,
            DaemonErrorCode::InvalidInput
        );
        assert_eq!(
            patch_thread_profile(&api, "orbis:main-console", &json!([1]))
                .unwrap_err()
                .code,
            DaemonErrorCode::InvalidInput
        );
    }
}
