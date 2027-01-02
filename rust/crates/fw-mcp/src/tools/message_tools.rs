//! MCP tools for the unified cross-provider thread mailbox (`message_send`, `message_poll`, `message_ack`).
#![forbid(unsafe_code)]

use super::byte_budget::serialized_len;
use super::daemon_client::{boolean, descriptor, id, integer, output, string, tool_error, validate};
use super::local_endpoint::Endpoint;
use super::rag_search::DaemonError;
use super::{BadArguments, ToolOutput};
use fw_contract::mailbox::{
    is_valid_address, is_valid_dedupe_key, MAX_ADDRESS_BYTES, MAX_BODY_BYTES, MAX_DEDUPE_KEY_BYTES,
    MAX_POLL_LIMIT, MAX_REFS, MAX_REF_BYTES, MAX_SUBJECT_BYTES, MESSAGES,
};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) const NAMES: &[&str] = &["message_send", "message_poll", "message_ack"];

// Every durable page is a subset of the 4 MiB mailbox plus JSON framing.
const MAX_MAILBOX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn tool(name: &str) -> Value {
    match name {
        "message_send" => descriptor(
            name,
            concat!(
                "Send a canonical mailbox message envelope to another thread or agent. ",
                "Enforces server-stamped sender identity, 4 KiB redacted body cap, dedupe_key ",
                "idempotency, bot-loop breaker, and fail-closed ML/Claude exclusion."
            ),
            json!({
                "from": string(MAX_ADDRESS_BYTES),
                "to": string(MAX_ADDRESS_BYTES),
                "kind": {
                    "type": "string",
                    "enum": ["note", "handoff", "bookmark_ref", "status", "completion", "pr_update"]
                },
                "urgency": {
                    "type": "string",
                    "enum": ["queue", "steer", "urgent"]
                },
                "subject": string(MAX_SUBJECT_BYTES),
                "body": string(MAX_BODY_BYTES),
                "refs": {
                    "type": "array",
                    "maxItems": MAX_REFS,
                    "items": { "type": "string", "minLength": 1, "maxLength": MAX_REF_BYTES }
                },
                "reply_to": id(),
                "dedupe_key": string(MAX_DEDUPE_KEY_BYTES),
                "ml_tainted": boolean()
            }),
            &["to", "kind", "subject", "body"],
            false,
            false,
        ),
        "message_poll" => descriptor(
            name,
            "Poll mailbox message envelopes for a recipient after a sequence cursor.",
            json!({
                "to": string(MAX_ADDRESS_BYTES),
                "since": integer(0, u64::MAX),
                "limit": integer(1, MAX_POLL_LIMIT as u64),
                "include_refused": boolean()
            }),
            &[],
            true,
            false,
        ),
        "message_ack" => descriptor(
            name,
            "Acknowledge a mailbox message envelope by ID (idempotent).",
            json!({ "id": id() }),
            &["id"],
            false,
            false,
        ),
        _ => unreachable!("unknown message tool"),
    }
}

fn validate_call(name: &str, args: &Map<String, Value>) -> Result<(), BadArguments> {
    validate(&tool(name), args)?;
    for field in ["from", "to"] {
        if let Some(addr) = args.get(field).and_then(Value::as_str) {
            if !is_valid_address(addr) {
                return Err(BadArguments(format!("invalid {field} address")));
            }
        }
    }
    if let Some(key) = args.get("dedupe_key").and_then(Value::as_str) {
        if !is_valid_dedupe_key(key) {
            return Err(BadArguments("invalid dedupe_key".to_owned()));
        }
    }
    Ok(())
}

/// Keep a complete prefix under the compact JSON budget. The daemon
/// orders by sequence, so shortening the cursor and setting has_more can only
/// shrink the metadata. Measure after redaction and include array separators.
pub(crate) fn fit_poll_page(page: &mut Value, since: u64, budget: usize) -> bool {
    let Some(messages) = page.get_mut("messages").and_then(Value::as_array_mut) else {
        return true;
    };
    let mut rows = std::mem::take(messages);
    let mut bytes = serialized_len(page);
    for (index, row) in rows.iter().enumerate() {
        bytes = bytes
            .saturating_add(serialized_len(row))
            .saturating_add(usize::from(index > 0));
        if bytes > budget {
            let Some(cursor) = rows[..index].last().and_then(|r| r["seq"].as_u64()) else {
                // A custom cap may be smaller than one envelope. Never skip it.
                *page = json!({"ok":false, "reason":"message_page_too_large",
                               "messages":[], "next_since":since, "has_more":true});
                return false;
            };
            rows.truncate(index);
            page["next_since"] = json!(cursor);
            page["has_more"] = json!(true);
            break;
        }
    }
    page["messages"] = Value::Array(rows);
    true
}

fn percent_encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn poll_route(args: &Map<String, Value>) -> String {
    let mut params = Vec::new();
    if let Some(to) = args.get("to").and_then(Value::as_str) {
        params.push(format!("to={}", percent_encode_query(to)));
    }
    if let Some(since) = args.get("since").and_then(Value::as_u64) {
        params.push(format!("since={since}"));
    }
    if let Some(limit) = args.get("limit").and_then(Value::as_u64) {
        params.push(format!("limit={limit}"));
    }
    if let Some(include_refused) = args.get("include_refused").and_then(Value::as_bool) {
        params.push(format!("include_refused={include_refused}"));
    }
    let mut route = String::from(MESSAGES);
    if !params.is_empty() {
        route.push('?');
        route.push_str(&params.join("&"));
    }
    route
}

fn request(
    endpoint: &Endpoint,
    method: &str,
    route: &str,
    body: Option<&Value>,
) -> Result<Value, ToolOutput> {
    let encoded = body.map(Value::to_string).unwrap_or_default();
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let (status, parsed) = endpoint.exchange(method, route, &encoded, deadline, MAX_MAILBOX_RESPONSE_BYTES)
        .map_err(|err| {
            let mut out = tool_error(match err {
                DaemonError::Unavailable => "daemon_endpoint_unavailable",
                other => other.reason(),
            });
            if let Some(code) = match err {
                DaemonError::HttpError(code) => Some(code),
                DaemonError::Unavailable => Some(503),
                _ => None,
            } {
                out.payload["http_status"] = json!(code);
            }
            out
        })?;
    if (200..=299).contains(&status) {
        return parsed.map_err(|err| tool_error(err.reason()));
    }
    let mut out = match parsed {
        Ok(Value::Object(map)) => {
            let reason = map
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("daemon_http_error");
            let mut err_out = tool_error(reason);
            if let Some(receipt) = map.get("receipt") {
                err_out.payload["receipt"] = receipt.clone();
            }
            err_out
        }
        _ => tool_error("daemon_http_error"),
    };
    out.payload["http_status"] = json!(status);
    Err(out)
}

fn caller_message_send_blocker(permission_mode: Option<&str>) -> Option<ToolOutput> {
    super::daemon_client::caller_requires_full_access(
        permission_mode,
        "message_send_requires_full_access",
        "Limited agent sessions cannot send cross-thread messages via message_send because recipient threads can execute outside the caller's permission limit.",
    )
}

pub(super) fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let caller_mode = std::env::var(super::daemon_client::PERMISSION_MODE_ENV).ok();
    handle_call_with_permission(name, args, skill_dir, caller_mode.as_deref())
}

fn handle_call_with_permission(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    caller_permission_mode: Option<&str>,
) -> Result<ToolOutput, BadArguments> {
    validate_call(name, args)?;
    if name == "message_send" {
        if let Some(blocker) = caller_message_send_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
    }
    Ok(output((|| {
        let endpoint = Endpoint::load(skill_dir).map_err(tool_error)?;
        match name {
            "message_send" => {
                request(&endpoint, "POST", "/v1/messages", Some(&Value::Object(args.clone())))
            }
            "message_poll" => {
                let route = poll_route(args);
                request(&endpoint, "GET", &route, None)
            }
            "message_ack" => {
                let id = args["id"].as_str().unwrap_or_default();
                request(&endpoint, "POST", &format!("/v1/messages/{id}/ack"), Some(&json!({})))
            }
            _ => unreachable!("unknown message tool"),
        }
    })()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{call_tool, list_tools};
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn mock_daemon(
        responses: Vec<(u16, Value)>,
    ) -> (std::path::PathBuf, std::thread::JoinHandle<Vec<(String, String)>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!(
            "fw-mcp-msg-test-{}-{port}",
            std::process::id()
        ));
        let daemon_dir = dir.join(crate::tools::rag_search::DAEMON_DIR);
        fs::create_dir_all(&daemon_dir).unwrap();
        let token = "a".repeat(48);
        fs::write(
            daemon_dir.join(crate::tools::rag_search::LOCAL_API_FILE),
            json!({"http_port": port, "token": token}).to_string(),
        )
        .unwrap();

        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut buf = vec![0u8; content_len];
                if content_len > 0 {
                    reader.read_exact(&mut buf).unwrap();
                }
                seen.push((
                    req_line.trim().to_owned(),
                    String::from_utf8_lossy(&buf).into_owned(),
                ));
                let encoded = body.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{encoded}",
                    encoded.len()
                )
                .unwrap();
            }
            seen
        });
        (dir, handle)
    }

    #[test]
    fn message_tools_are_registered_in_registry_and_roundtrip_send_poll_ack() {
        let (dir, server) = mock_daemon(vec![
            (
                201,
                json!({
                    "schema_version": 1,
                    "deduplicated": false,
                    "message": {
                        "id": "msg_1", "seq": 1, "ts": "2026-12-20T10:00:00Z",
                        "from": "orbis:main-console", "to": "orbis:worker-1",
                        "kind": "handoff", "urgency": "queue",
                        "subject": "wave 2a", "body": "done", "refs": ["pr:1"], "state": "queued"
                    }
                }),
            ),
            (
                200,
                json!({
                    "schema_version": 1,
                    "messages": [{
                        "id": "msg_1", "seq": 1, "ts": "2026-12-20T10:00:00Z",
                        "from": "orbis:main-console", "to": "orbis:worker-1",
                        "kind": "handoff", "urgency": "queue",
                        "subject": "wave 2a", "body": "done", "refs": ["pr:1"], "state": "queued"
                    }],
                    "latest_sequence": 1, "discarded_through": 0, "next_since": 1, "has_more": false
                }),
            ),
            (
                200,
                json!({
                    "schema_version": 1,
                    "already_acked": false,
                    "message": {
                        "id": "msg_1", "seq": 1, "ts": "2026-12-20T10:00:00Z",
                        "from": "orbis:main-console", "to": "orbis:worker-1",
                        "kind": "handoff", "urgency": "queue",
                        "subject": "wave 2a", "body": "done", "refs": ["pr:1"], "state": "acked"
                    }
                }),
            ),
            (
                409,
                json!({
                    "schema_version": 1,
                    "error": { "code": "claude_ml_context_excluded" },
                    "receipt": { "id": "msg_2", "state": "refused" }
                }),
            ),
        ]);

        let listed: Vec<String> = list_tools(&dir)
            .into_iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect();
        for name in NAMES {
            assert!(listed.contains(&(*name).to_owned()), "missing {name}");
        }

        let send_args = json!({
            "to": "orbis:worker-1",
            "kind": "handoff",
            "subject": "wave 2a",
            "body": "done",
            "refs": ["pr:1"],
            "dedupe_key": "k1"
        })
        .as_object()
        .cloned()
        .unwrap();
        let sent = call_tool("message_send", &send_args, &dir, None, 0.0).unwrap();
        assert!(!sent.is_error, "{:?}", sent.payload);
        assert_eq!(sent.payload["message"]["id"], "msg_1");

        let poll_args = json!({"to": "orbis:worker-1", "since": 0, "limit": 10})
            .as_object()
            .cloned()
            .unwrap();
        let polled = call_tool("message_poll", &poll_args, &dir, None, 0.0).unwrap();
        assert!(!polled.is_error);
        assert_eq!(polled.payload["messages"][0]["id"], "msg_1");

        let ack_args = json!({"id": "msg_1"}).as_object().cloned().unwrap();
        let acked = call_tool("message_ack", &ack_args, &dir, None, 0.0).unwrap();
        assert!(!acked.is_error);
        assert_eq!(acked.payload["message"]["state"], "acked");

        // 409 claude_ml_context_excluded preserves error code, http_status, and receipt.
        let ml_args = json!({
            "to": "orbis:claude-reviewer",
            "kind": "note",
            "subject": "rag",
            "body": "embeddings",
            "ml_tainted": true
        })
        .as_object()
        .cloned()
        .unwrap();
        let refused = call_tool("message_send", &ml_args, &dir, None, 0.0).unwrap();
        assert!(refused.is_error);
        assert_eq!(refused.payload["http_status"], 409);
        assert_eq!(refused.payload["reason"], "claude_ml_context_excluded");
        assert_eq!(refused.payload["receipt"]["state"], "refused");

        let requests = server.join().unwrap();
        assert_eq!(requests[0].0, "POST /v1/messages HTTP/1.1");
        assert_eq!(
            requests[1].0,
            "GET /v1/messages?to=orbis%3Aworker-1&since=0&limit=10 HTTP/1.1"
        );
        assert_eq!(requests[2].0, "POST /v1/messages/msg_1/ack HTTP/1.1");
        assert_eq!(requests[3].0, "POST /v1/messages HTTP/1.1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn message_poll_retries_401_and_reads_large_pages() {
        let rows = vec![json!({"body": "a".repeat(MAX_BODY_BYTES)}); 100];
        let (dir, server) = mock_daemon(vec![
            (401, json!({})),
            (200, json!({"messages": rows, "has_more": true, "next_since": 100})),
        ]);
        let out = call_tool("message_poll", &Map::new(), &dir, None, 0.0).unwrap();
        assert!(!out.is_error, "{:?}", out.payload);
        assert_eq!(out.payload["messages"].as_array().unwrap().len(), 100);
        assert_eq!(out.payload["next_since"], 100);
        assert_eq!(server.join().unwrap().len(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn message_poll_stdio_preserves_complete_envelopes_and_resumable_cursor() {
        let rows: Vec<_> = (1..=100)
            .map(|n| {
                json!({
                    "id": format!("msg-{n}"), "seq": n * 2, "ts":"2026-12-20T10:00:00Z",
                    "from":"delegate:sender", "to":"orbis:worker", "kind":"note", "urgency":"queue",
                    "subject":"hi", "body":"\u{6587}\n".repeat(MAX_BODY_BYTES / 4),
                    "refs":[], "state":"queued", "ml_tainted":false
                })
            })
            .collect();
        let mut offset = 0;
        let mut since = 0;
        let mut pages = 0;
        while offset < rows.len() {
            let page = json!({"schema_version":1, "messages":&rows[offset..],
                    "next_since":200, "has_more":false, "latest_sequence":212, "discarded_through":0});
            let (dir, server) = mock_daemon(vec![(200, page)]);
            let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":"message_poll","arguments":{"since":since,"limit":100}}});
            let input = format!("{request}\n");
            let mut output = Vec::new();
            crate::serve_stdio(
                crate::ServerConfig::new(dir.clone()),
                std::io::Cursor::new(input.into_bytes()),
                &mut output,
            )
            .unwrap();
            let wire: Value = serde_json::from_slice(&output).unwrap();
            let result = &wire["result"];
            assert_eq!(result["isError"], false, "{wire}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.len() <= crate::compact::DEFAULT_MAX_TOOL_TEXT_BYTES);
            assert!(result.get("structuredContent").is_none());
            let page: Value = serde_json::from_str(text).unwrap();
            assert_eq!(page["latest_sequence"], 212);
            let batch = page["messages"].as_array().unwrap();
            assert!(!batch.is_empty());
            assert_eq!(batch, &rows[offset..offset + batch.len()]);
            offset += batch.len();
            assert_eq!(page["has_more"], offset < rows.len());
            assert_eq!(page["next_since"], rows[offset - 1]["seq"]);
            assert!(server.join().unwrap()[0]
                .0
                .contains(&format!("since={since}&limit=100")));
            since = page["next_since"].as_u64().unwrap();
            pages += 1;
            let _ = fs::remove_dir_all(dir);
        }
        assert!(pages > 1);
    }

    #[test]
    fn tiny_page_budget_keeps_the_original_cursor() {
        let mut page = json!({"messages":[{"seq":91,"body":"x".repeat(500)}],
                                  "next_since":91,"has_more":false});
        assert!(!fit_poll_page(&mut page, 80, 256));
        assert_eq!(page["next_since"], 80);
        assert_eq!(page["has_more"], true);
        assert!(page.to_string().len() <= 256);
    }

    #[test]
    fn message_tools_validate_arguments_before_contacting_daemon() {
        let dir = Path::new(".");
        for body in ["", " \t\n", "\u{2003}", "a\0b", " ok "] {
            let args = json!({"to": "a", "kind": "note", "subject": "s", "body": body});
            let valid = validate_call("message_send", args.as_object().unwrap()).is_ok();
            assert_eq!(valid, body == " ok ");
        }
        let bad_kind = json!({"to": "a", "kind": "invalid", "subject": "s", "body": "b"})
            .as_object()
            .cloned()
            .unwrap();
        assert!(handle_call("message_send", &bad_kind, dir).is_err());

        let huge = json!({
            "to": "a", "kind": "note", "subject": "s",
            "body": "x".repeat(MAX_BODY_BYTES + 1)
        })
        .as_object()
        .cloned()
        .unwrap();
        assert!(handle_call("message_send", &huge, dir).is_err());

        let bad_to = json!({"to": "../escape", "kind": "note", "subject": "s", "body": "b"})
            .as_object()
            .cloned()
            .unwrap();
        assert!(handle_call("message_send", &bad_to, dir).is_err());

        let bad_ack = json!({"id": "../bad"}).as_object().cloned().unwrap();
        assert!(handle_call("message_ack", &bad_ack, dir).is_err());
    }

    #[test]
    fn message_send_refuses_limited_caller_permission_modes_while_poll_and_ack_stay_open() {
        let send = json!({"to": "orbis:main-console", "kind": "note", "subject": "s", "body": "b"});
        let poll = json!({"since": 0, "limit": 5});
        let ack = json!({"id": "msg_1"});
        let missing = Path::new("unused-nonexistent-skill-dir");

        for mode in ["read_only", "supervised", "auto_accept_edits", "auto", "unknown"] {
            let out = handle_call_with_permission(
                "message_send",
                send.as_object().unwrap(),
                missing,
                Some(mode),
            )
            .expect("limited caller returns structured blocker");
            assert!(out.is_error, "{mode}");
            assert_eq!(out.payload["ok"], false, "{mode}");
            assert_eq!(
                out.payload["reason"], "message_send_requires_full_access",
                "{mode}"
            );
            assert_eq!(out.payload["caller_permission_mode"], mode, "{mode}");

            for (tool, args) in [("message_poll", &poll), ("message_ack", &ack)] {
                let allowed = handle_call_with_permission(
                    tool,
                    args.as_object().unwrap(),
                    missing,
                    Some(mode),
                )
                .expect("poll/ack stays open");
                assert_ne!(
                    allowed.payload["reason"], "message_send_requires_full_access",
                    "{tool} {mode}"
                );
            }
        }

        for allowed in [None, Some(""), Some("full_access"), Some(" FULL_ACCESS ")] {
            assert!(caller_message_send_blocker(allowed).is_none(), "{allowed:?}");
            let out = handle_call_with_permission(
                "message_send",
                send.as_object().unwrap(),
                missing,
                allowed,
            )
            .expect("allowed caller proceeds past permission gate");
            assert_ne!(
                out.payload["reason"], "message_send_requires_full_access",
                "{allowed:?}"
            );
        }
    }
}
