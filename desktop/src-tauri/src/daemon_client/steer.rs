//! Active-turn steer only. IPC cannot drain, acknowledge or target a prompt by ID.
use super::{
    encode_json_body, request_object_client, valid_resource_id, DaemonClientError, DaemonErrorCode,
    DaemonNextAction, LocalApi,
};
use serde_json::{json, Value};

const ROUTE_STEER: &str = "/v1/prompt/steer";
const MAX_MESSAGE_BYTES: usize = 4 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024;
const MAX_THREAD_ID_BYTES: usize = 128;
const MAX_CLIENT_REQUEST_ID_BYTES: usize = 128;

/// Extend the shared HTTP error decoder without relaying arbitrary upstream strings.
pub(super) fn allowlisted_code(
    raw: &str,
) -> Option<(&'static str, DaemonNextAction, &'static str)> {
    use DaemonNextAction::{CheckStatus, Configure, VerifyOutcome, Wait};
    let code = [
        "thread_idle",
        "steer_turn_mismatch",
        "thread_prompt_already_running",
        "run_finished",
        "thread_busy",
        "prompt_busy",
        "duplicate_request_id",
        "client_request_id_conflict",
        "steer_queue_full",
        "steer_queue_unavailable",
        "steer_store_unavailable",
        "estop_active",
        "estop_unavailable",
        "invalid_request_id",
        "invalid_id",
        "empty_steer",
        "invalid_steer",
        "payload_too_large",
    ]
    .into_iter()
    .find(|code| *code == raw)?;
    let (action, message) = match code {
        "thread_idle" | "run_finished" => (CheckStatus, "The turn has ended."),
        "steer_turn_mismatch" => (CheckStatus, "A different turn is active."),
        "prompt_busy" | "thread_busy" | "thread_prompt_already_running" => {
            (Wait, "The daemon is busy.")
        }
        "duplicate_request_id" | "client_request_id_conflict" => (
            VerifyOutcome,
            "Request ID already used. Check the thread before resending.",
        ),
        "steer_queue_full" | "steer_queue_unavailable" | "steer_store_unavailable" => {
            (Wait, "The steer queue is full or unavailable.")
        }
        "estop_active" => (CheckStatus, "Emergency stop is on. Message not sent."),
        "estop_unavailable" => (
            CheckStatus,
            "Orbis could not check the emergency stop. Message not sent.",
        ),
        _ => (Configure, "Invalid request identifier, message or size."),
    };
    Some((code, action, message))
}

fn request_body(
    thread_id: &str,
    message: &str,
    request_id: &str,
    expected_request_id: Option<&str>,
) -> Result<Vec<u8>, DaemonClientError> {
    // Match is_valid_thread_output_id for namespaced threads and validate_id for dedup keys.
    if !(1..=MAX_THREAD_ID_BYTES).contains(&thread_id.len())
        || thread_id == "."
        || thread_id.contains("..")
        || !thread_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
        || !valid_resource_id(request_id)
        || message.len() > MAX_BODY_BYTES
        || !(1..=MAX_MESSAGE_BYTES).contains(&message.trim().len())
        || message.contains('\0')
    {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let mut payload = json!({
        "thread_id": thread_id, "message": message, "requestId": request_id, "whenIdle": "reject"
    });
    if let Some(id) = expected_request_id {
        // Match the parent prompt's client_request_id, not the steer's dedup key.
        if !(1..=MAX_CLIENT_REQUEST_ID_BYTES).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        payload["expectedRequestId"] = json!(id);
    }
    let body = encode_json_body(&payload)?;
    if body.len() > MAX_BODY_BYTES {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    Ok(body)
}

pub(crate) fn steer_thread(
    api: &LocalApi,
    thread_id: &str,
    message: &str,
    request_id: &str,
    expected_request_id: Option<&str>,
) -> Result<Value, DaemonClientError> {
    let body = request_body(thread_id, message, request_id, expected_request_id)?;
    let response = request_object_client(api, "POST", ROUTE_STEER, Some(&body))?;
    // Only receipt metadata crosses IPC. Both transports share the binding checks in midTurn.ts.
    let reply = Value::Object(response);
    let item = &reply["steer"];
    Ok(json!({
        "schema_version": reply["schema_version"],
        "ok": reply["ok"],
        "delivery": reply["delivery"],
        "delivered_mode": reply["delivered_mode"],
        "steer_id": reply["steer_id"],
        "prompt_id": reply["prompt_id"],
        "target_active": reply["target_active"],
        "queued_count": reply["queued_count"],
        "steer": {
            "id": item["id"], "target_id": item["target_id"],
            "requestId": item["requestId"], "status": item["status"]
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::super::{test_support::serve_once, validate_local_api};
    use super::*;

    #[test]
    fn post_binds_thread_and_request_without_forwarding_echoed_text() {
        let (port, server) = serve_once(concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n",
            r#"{"schema_version":1,"ok":true,"delivery":"active_turn","target_active":true,"queued_count":1,"delivered_mode":"steered","steer_id":"steer_1","prompt_id":"p1","#,
            r#""steer":{"id":"steer_1","target_id":"t:1","requestId":"req1","status":"waiting","message":"echo"}}"#
        ));
        let api = validate_local_api(&json!({
            "port": 1, "token": "a".repeat(40), "instance": "i", "http_port": port
        }))
        .unwrap()
        .unwrap();
        let reply = steer_thread(&api, "t:1", "change\nthis", "req1", Some("parent.turn")).unwrap();
        assert_eq!(reply["delivered_mode"], "steered");
        assert_eq!(reply["steer_id"], "steer_1");
        assert_eq!(reply["prompt_id"], "p1");
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /v1/prompt/steer HTTP/1.1\r\n"));
        let body = request.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!({
                "thread_id": "t:1", "message": "change\nthis", "requestId": "req1", "whenIdle": "reject",
                "expectedRequestId": "parent.turn"
            })
        );
        assert_eq!(
            reply["steer"],
            json!({
                "id": "steer_1", "target_id": "t:1", "requestId": "req1", "status": "waiting"
            })
        );
    }

    #[test]
    fn omits_only_an_absent_parent_request_id() {
        let body = request_body("t", "hi", "r", None).unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert!(payload.get("expectedRequestId").is_none());
        for id in ["", "a:b", &"x".repeat(129)] {
            assert_eq!(
                request_body("t", "hi", "r", Some(id)).unwrap_err().code,
                DaemonErrorCode::InvalidInput
            );
        }
    }

    #[test]
    fn rejects_bad_targets_keys_and_oversized_json() {
        for (thread, text, key) in [
            ("..", "hi", "r"),
            ("t/x", "hi", "r"),
            ("t", " ", "r"),
            ("t", "a\0b", "r"),
            ("t", "hi", ""),
            ("t", "hi", "a:b"),
        ] {
            assert_eq!(
                request_body(thread, text, key, None).unwrap_err().code,
                DaemonErrorCode::InvalidInput
            );
        }
        assert!(request_body("t", &"é".repeat(2048), "r", None).is_ok());
        assert!(request_body("t", &"é".repeat(2049), "r", None).is_err());
        assert!(request_body("t", &"\"".repeat(4096), "r", None).is_err());
    }

    #[test]
    fn preserves_known_failures_in_the_shared_http_decoder() {
        for (status, code) in [
            (409, "thread_idle"),
            (409, "steer_turn_mismatch"),
            (409, "thread_prompt_already_running"),
            (409, "duplicate_request_id"),
            (429, "prompt_busy"),
            (429, "steer_queue_full"),
            (503, "steer_store_unavailable"),
            (503, "estop_active"),
            (503, "estop_unavailable"),
        ] {
            let body = json!({"error": {"code": code, "message": "private"}}).to_string();
            let error = DaemonClientError::from_http_error(status, body.as_bytes());
            assert_eq!(error.daemon_code, Some(code));
            assert!(!error.message.contains("private"));
        }
        assert!(allowlisted_code("private").is_none());
        let message = |code| allowlisted_code(code).unwrap().2;
        assert!(message("estop_active").contains("Emergency stop is on"));
        assert!(message("estop_unavailable").contains("could not check the emergency stop"));
    }
}
