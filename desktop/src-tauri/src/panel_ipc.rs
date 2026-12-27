//! Tauri IPC bridge for the desktop Panels and Schedules views. A panel names one exact `(method, route)`
//! pair from `PANEL_ROUTES`; anything else is rejected before a socket opens. The request goes through the
//! loopback-only, bearer-authenticated `daemon_client`, so the window never holds the credential.
//!
//! Fail-closed: an unlisted route, a body on a read, a missing body on a write or any daemon failure returns a
//! `DaemonClientError` with a fixed code. Errors never carry request text, reply text or the token.

use serde_json::Value;

mod settings_put;
mod monitoring;
use monitoring::{EVENTS, SETTLEMENT, WATCH};

use crate::daemon_client::{
    encode_json_body, request_object_client_deadline, DIAGNOSTICS_IO_DEADLINE, IO_DEADLINE, DaemonClientError, DaemonErrorCode, LocalApi,
};

const LOCAL_ESTOP: &str = "/v1/estop";
const THREAD_PROXY: &str = "/v1/peers?scope=thread_proxy";
const DECIDE: &str = "/v1/approvals/{id}/decide";
const RUNTIME_CANCEL: &str = "/v1/runtime-requests/{id}/cancel";
const BACKLOG_RELEASE: &str = "/v1/backlog/{id}/release";
const WORKTREE: &str = "/v1/worktrees/{id}";
const AGENT_MEMORY: &str = "/v1/memory-files/global__agent__{id}";
const CONNECTOR_TEST: &str = "/v1/connectors/{id}/test";
const RESTART_WHEN_IDLE: &str = "/v1/updater/restart-when-idle";
const RESTART_CANCEL: &str = "/v1/updater/restart-cancel";
const RESTART_FORCE: &str = "/v1/updater/restart-force";
const PROVIDERS: &[&str] = &["claude", "codex", "codex_api", "gemini", "bonsai", "ollama"];
const MAX_MEMORY_FILE_BYTES: usize = 32 * 1024;
const MAX_MEMORY_PUT_BODY_BYTES: usize = 48 * 1024;
const SKILLS: &str = "/v1/skills";
const CONNECTORS: &str = "/v1/connectors";
const PRETOOL_RULES: &str = "/v1/hooks/pretool-rules";
const BLUEPRINT_INSTANTIATE: &str = "/v1/schedules/blueprints/{id}/instantiate";
const SCHEDULE_INCIDENT: &str = "/v1/schedules/incidents/{id}";

fn panel_deadline(route: &str) -> std::time::Duration {
    match route {
        THREAD_PROXY => std::time::Duration::from_secs(25),
        "/v1/fleet/threads" => std::time::Duration::from_secs(4),
        "/v1/diagnostics/export" => DIAGNOSTICS_IO_DEADLINE,
        "/v1/worktrees/prune" => std::time::Duration::from_secs(60),
        _ => IO_DEADLINE,
    }
}

fn route_param<'a>(pattern: &str, route: &'a str) -> Option<&'a str> {
    let (prefix, suffix) = pattern.split_once("{id}")?;
    route.strip_prefix(prefix)?.strip_suffix(suffix)
}

/// The daemon's worktree and connector ids: an ASCII alphanumeric, then alphanumerics, `_` or `-`.
fn item_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// A memory agent id: lowercase, no `__` (the daemon also refuses its reserved and device names).
fn memory_id(id: &str) -> bool {
    item_id(id) && !id.contains("__") && id.bytes().all(|b| !b.is_ascii_uppercase())
}

fn matches_route(pattern: &str, route: &str) -> bool {
    if matches!(pattern, EVENTS | SETTLEMENT) { return monitoring::turn_route(pattern, route); }
    let Some(id) = route_param(pattern, route) else { return pattern == route };
    match pattern {
        DECIDE | RUNTIME_CANCEL => id.starts_with("apr-") && id.len() > 4 && valid_identifier(id),
        WORKTREE => item_id(id) && id != "prune",
        CONNECTOR_TEST | BLUEPRINT_INSTANTIATE | BACKLOG_RELEASE => item_id(id),
        AGENT_MEMORY => memory_id(id),
        SCHEDULE_INCIDENT => id.parse::<i64>().is_ok_and(|n| n > 0 && n.to_string() == id),
        _ => false,
    }
}

/// Every route a desktop panel may reach, with whether the reply stamps `schema_version`.
pub const PANEL_ROUTES: &[(&str, &str, bool)] = &[
    ("GET", LOCAL_ESTOP, false),
    ("POST", LOCAL_ESTOP, false),
    ("DELETE", LOCAL_ESTOP, false),
    ("GET", "/v1/fleet/threads", true),
    ("GET", "/v1/traces/spans", true),
    ("POST", THREAD_PROXY, true),
    ("GET", "/v1/peers/identity", true),
    ("POST", "/v1/peers/identity/host", true),
    ("POST", "/v1/peers/identity/pin", true),
    ("POST", "/v1/peers/identity/rotate", true),
    ("POST", "/v1/peers/identity/revoke", true),
    ("PATCH", "/v1/toggles", true),
    ("GET", EVENTS, true),
    ("GET", SETTLEMENT, true),
    ("GET", WATCH, true),
    ("PATCH", WATCH, true),
    ("GET", "/v1/loops/catalog", true),
    ("POST", "/v1/loops/toggle", true),
    ("GET", "/v1/rag/contents", false),
    ("GET", "/v1/rag/policy", true),
    ("PUT", "/v1/rag/policy", true),
    ("GET", "/v1/context-policy", true),
    ("PUT", "/v1/context-policy", true),
    ("GET", "/v1/tailscale/status", true),
    ("GET", "/v1/updater/status", true),
    ("POST", "/v1/updater/remove", true),
    ("POST", "/v1/updater/restore", true),
    ("POST", RESTART_WHEN_IDLE, false),
    ("POST", RESTART_CANCEL, false),
    ("POST", RESTART_FORCE, false),
    ("GET", "/v1/providers/auth", true),
    ("GET", "/v1/models/catalog", true),
    ("GET", "/v1/backlog", false),
    ("GET", "/v1/slot-refill/pools", true),
    ("POST", BACKLOG_RELEASE, false),
    ("GET", "/v1/approvals", true),
    ("POST", DECIDE, true),
    ("GET", "/v1/runtime-requests", true),
    ("POST", RUNTIME_CANCEL, true),
    ("GET", "/v1/backlog/bookmarks", true),
    ("PUT", "/v1/backlog/bookmarks", true),
    ("GET", "/v1/rag/telemetry", true),
    ("GET", "/v1/team/roster", true),
    ("POST", "/v1/team/invite", true),
    ("POST", "/v1/team/role", true),
    ("GET", "/v1/glasses/hud", true),
    // Desktop Wiring Slice S4: agents, commercial ops, Pro power and safety reads. No PUT is allowed.
    ("GET", "/v1/mcp", true),
    ("POST", "/v1/mcp/servers", true),
    ("POST", "/v1/providers/test", false),
    ("GET", "/v1/health", true),
    ("GET", "/v1/doctor", true),
    ("POST", "/v1/diagnostics/export", true),
    ("GET", "/v1/token-economics", true),
    ("POST", "/v1/worktrees/prune", false),
    ("GET", "/v1/file-policy", false),
    ("GET", "/v1/grants", true),
    ("GET", "/v1/hook-timers", true),
    ("GET", "/v1/custom-scripts", true),
    ("GET", "/v1/custom-scripts/config", true),
    // Remaining panel wiring: approved worktree removal, agent memory files, and contracts the daemon adds next.
    ("DELETE", WORKTREE, true),
    ("GET", AGENT_MEMORY, true),
    ("PUT", AGENT_MEMORY, true),
    ("POST", "/v1/hooks/safety", true),
    ("POST", "/v1/hooks/guard-preview", true),
    ("POST", "/v1/hooks/guard-rules", true),
    ("POST", CONNECTOR_TEST, true),
    ("GET", SKILLS, true),
    ("PUT", SKILLS, true),
    ("GET", CONNECTORS, true),
    ("PUT", CONNECTORS, true),
    ("GET", PRETOOL_RULES, true),
    ("PUT", PRETOOL_RULES, true),
    // Automation blueprints: list them, and create a paused schedule from one.
    ("GET", "/v1/schedules/blueprints", true),
    ("POST", BLUEPRINT_INSTANTIATE, true),
    // Schedule incidents: list them, and acknowledge or resolve one.
    ("GET", "/v1/schedules/incidents", true),
    ("PATCH", SCHEDULE_INCIDENT, true),
];

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelRequest {
    pub method: String,
    pub route: String,
    #[serde(default)]
    pub body: Option<Value>,
}

fn valid_identifier(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_command(command: &str) -> bool {
    let bytes = command.as_bytes();
    let drive =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\');
    let absolute = drive || command.starts_with('/');
    let path = if drive { &command[2..] } else { command };
    !path.is_empty()
        && !path.starts_with('-')
        && path.trim() == path
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b'\\') || (absolute && b == b' ')
        })
}

// The daemon infers stdio from command. The panel never supplies a URL, environment or extra targets.
fn valid_mcp_add(body: &serde_json::Map<String, Value>) -> bool {
    body.len() == 5
        && body.get("name").and_then(Value::as_str).is_some_and(valid_identifier)
        && body.get("command").and_then(Value::as_str).is_some_and(valid_command)
        && body.get("args").and_then(Value::as_array).is_some_and(|args| {
            args.iter().all(|a| {
                a.as_str()
                    .is_some_and(|s| !s.trim().is_empty() && !s.contains(char::is_control))
            })
        })
        && body
            .get("env")
            .is_some_and(|env| env.as_object().is_some_and(|map| map.is_empty()))
        && body.get("targets") == Some(&serde_json::json!(["claude", "codex"]))
}

// Only the desktop's toggle and override fields are writable. Null resets an override.
// The daemon resolves catalog IDs and checks the exact schedule against its cron parser.
fn valid_loop_change(body: &serde_json::Map<String, Value>) -> bool {
    body.len() > 1
        && body.get("id").and_then(Value::as_str).is_some_and(valid_identifier)
        && body.iter().all(|(key, value)| match key.as_str() {
            "id" => true,
            "enabled" => value.is_boolean(),
            "provider" => {
                value.is_null()
                    || value.as_str().is_some_and(|s| {
                        (1..=32).contains(&s.len())
                            && s.bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
                    })
            }
            "cadence" => {
                value.is_null()
                    || value.as_str().is_some_and(|s| {
                        (1..=64).contains(&s.len())
                            && s.trim() == s
                            && (s
                                .strip_suffix(['s', 'm', 'h', 'd'])
                                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                                || (s.split_ascii_whitespace().count() == 5
                                    && s.bytes().all(|b| b.is_ascii_digit() || b" */,-".contains(&b))))
                    })
            }
            _ => false,
        })
}

// Content plus either a create-only flag or the expected SHA-256 of the file being replaced.
fn valid_memory_put(payload: &Value) -> bool {
    let Some(body) = payload.as_object() else { return false };
    let hex = |v: &Value| v.as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    body.len() == 2
        && body.get("content").and_then(Value::as_str).is_some_and(|c| c.len() <= MAX_MEMORY_FILE_BYTES)
        && (body.get("create_only") == Some(&Value::Bool(true)) || body.get("expected_sha256").is_some_and(hex))
}

fn objects(value: &Value, max: usize) -> bool {
    value.as_array().is_some_and(|items| items.len() <= max && items.iter().all(Value::is_object))
}

fn valid_safety_change(body: &serde_json::Map<String, Value>) -> bool {
    body.len() == 2
        && body.get("master_disable_hooks").is_some_and(Value::is_boolean)
        && body.get("enabled_by_id").and_then(Value::as_object).is_some_and(|ids| {
            (1..=32).contains(&ids.len()) && ids.iter().all(|(id, on)| valid_identifier(id) && on.is_boolean())
        })
}

/// One `PUT` body the settings panels may send, with its byte limit.
fn valid_settings_put(route: &str, payload: &Value) -> Option<usize> {
    let body = payload.as_object()?;
    let (key, valid_item, max_items, limit): (_, fn(&Value) -> bool, _, _) = match route {
        SKILLS => ("skills", settings_put::skill, 128, 256 * 1024),
        CONNECTORS => ("connectors", settings_put::connector, settings_put::MAX_CONNECTORS, 64 * 1024),
        PRETOOL_RULES => ("rules", settings_put::pretool_rule, settings_put::MAX_PRETOOL_RULES, 256 * 1024),
        _ => return None,
    };
    let items = body.get(key)?.as_array()?;
    let ids: std::collections::HashSet<_> = items.iter().filter_map(|item| item["id"].as_str()).collect();
    (body.len() == 1 && items.len() <= max_items && ids.len() == items.len() && items.iter().all(valid_item)).then_some(limit)
}

// Slot values only: the panel cannot choose a status, so the daemon creates the schedule paused.
fn valid_instantiate(body: &serde_json::Map<String, Value>) -> bool {
    let value = |v: &Value| v.is_string() || v.as_array().is_some_and(|items| items.len() <= 7 && items.iter().all(Value::is_string));
    body.len() == 2
        && body.get("client_request_id").and_then(Value::as_str).is_some_and(valid_identifier)
        && body.get("values").and_then(Value::as_object).is_some_and(|values| values.len() <= 12 && values.values().all(value))
}

fn valid_peer_fields(payload: &Value, required: &[&str], optional: &[&str]) -> bool {
    let Some(body) = payload.as_object() else { return false };
    required.iter().all(|key| body.contains_key(*key)) && body.iter().all(|(key, value)| {
        if optional.contains(&key.as_str()) {
            if value.is_null() { return true; }
            if key == "overlap_secs" { return value.as_u64().is_some_and(|n| n <= 86_400); }
        } else if !required.contains(&key.as_str()) {
            return false;
        }
        value.as_str().is_some_and(|s| !s.trim().is_empty() && !s.chars().any(char::is_control)
            && (!key.ends_with("public_key_hex") || (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))))
    })
}

fn valid_post(route: &str, payload: &Value) -> bool {
    let Some(body) = payload.as_object() else { return false };
    let fields = |keys: &[&str]| body.len() == keys.len() && keys.iter().all(|key| {
        payload[*key].as_str().is_some_and(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
    });
    match route {
        LOCAL_ESTOP => body.is_empty(),
        "/v1/peers/identity/host" => body.len() == 2 && body.contains_key("peer_id") &&
            match payload["action"].as_str() {
                Some("init") => fields(&["action", "peer_id"]),
                Some("stage" | "activate" | "discard") => payload["peer_id"].is_null(),
                _ => false,
            },
        "/v1/peers/identity/pin" => valid_peer_fields(payload, &["peer_id", "public_key_hex"], &["label", "key_id"]),
        "/v1/peers/identity/rotate" => valid_peer_fields(payload, &["peer_id", "new_public_key_hex"], &["new_key_id", "overlap_secs"]),
        "/v1/peers/identity/revoke" => valid_peer_fields(payload, &["peer_id"], &["key_id"]),
        THREAD_PROXY => {
            let target = ["peer_id", "thread_id", "source"];
            target.iter().all(|key| payload[*key].as_str().is_some_and(|s|
                !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)))
                && matches!(payload["source"].as_str(), Some("t3" | "daemon"))
                && (body.len() == 3 || (body.len() == 5 && payload["source"] == "t3"
                    && payload["message"].as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= 16384)
                    && payload["client_request_id"].as_str().is_some_and(item_id)))
        }
        DECIDE => fields(&["decision", "revision", "attemptId", "actor"])
            && matches!(payload["decision"].as_str(), Some("approve" | "reject"))
            && payload["actor"] == "desktop",
        BACKLOG_RELEASE => payload == &serde_json::json!({"force": true}),
        RUNTIME_CANCEL => fields(&["reason"]) && payload["reason"] == "operator_cancelled",
        "/v1/team/invite" => fields(&["name", "handle", "role"]),
        "/v1/team/role" => fields(&["id", "role"]),
        "/v1/loops/toggle" => valid_loop_change(body),
        "/v1/mcp/servers" => valid_mcp_add(body),
        "/v1/providers/test" => body.len() == 1 && payload["provider"].as_str().is_some_and(|p| PROVIDERS.contains(&p)),
        "/v1/hooks/safety" => valid_safety_change(body),
        "/v1/hooks/guard-preview" => body.len() == 4
            && payload["matcherType"] == "command_regex"
            && objects(&payload["currentPolicy"], 64)
            && payload["draftRule"].is_object()
            && objects(&payload["examples"], 32),
        "/v1/hooks/guard-rules" => body.len() == 1
            && payload["draft"]["kind"].is_string()
            && payload["draft"]["id"].as_str().is_some_and(valid_identifier),
        CONNECTOR_TEST => body.is_empty(),
        BLUEPRINT_INSTANTIATE => valid_instantiate(body),
        "/v1/diagnostics/export" | "/v1/updater/remove" | "/v1/updater/restore" => body.is_empty(),
        RESTART_WHEN_IDLE => body.iter().all(|(key, value)| match key.as_str() {
            "deadline_s" => value.as_u64().is_some_and(|s| (10..=1800).contains(&s)),
            "on_deadline" => matches!(value.as_str(), Some("reopen" | "restart")),
            _ => false,
        }),
        RESTART_CANCEL => fields(&["request_id"]),
        RESTART_FORCE => body.len() == 2
            && payload["request_id"].as_str().is_some_and(valid_identifier)
            && payload["interrupt_running_work"] == true,
        "/v1/worktrees/prune" => payload == &serde_json::json!({"dry_run": true}),
        _ => false,
    }
}

fn valid_incident_patch(payload: &Value) -> bool {
    ["acknowledged", "resolved"].iter().any(|status| payload == &serde_json::json!({"status": status}))
}

/// Sends one allowlisted panel request and returns the daemon's JSON object.
pub fn daemon_request(api: &LocalApi, request: PanelRequest) -> Result<Value, DaemonClientError> {
    let Some(&(method, route, schema)) = PANEL_ROUTES
        .iter()
        .find(|(m, r, _)| *m == request.method && matches_route(r, &request.route))
    else {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    };
    let body = match (method, request.body) {
        ("PATCH", Some(ref payload)) if route == "/v1/toggles"
            && ["observe", "require"].iter().any(|mode| payload == &serde_json::json!({"peer_verify_mode": mode})) => {
            Some(encode_json_body(payload)?)
        }
        ("PATCH", Some(ref payload)) if route == WATCH && monitoring::watch_patch(payload) => {
            Some(encode_json_body(payload)?)
        }
        ("PATCH", Some(ref payload)) if route == SCHEDULE_INCIDENT && valid_incident_patch(payload) => {
            Some(encode_json_body(payload)?)
        }
        ("GET" | "DELETE", None) => None,
        ("PUT", Some(ref payload)) if route == AGENT_MEMORY => {
            let encoded = encode_json_body(payload)?;
            if !valid_memory_put(payload) || encoded.len() > MAX_MEMORY_PUT_BODY_BYTES {
                return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
            }
            Some(encoded)
        }
        ("PUT", Some(ref payload)) if route == "/v1/backlog/bookmarks" => {
            if !payload.as_object().is_some_and(|o| o.len() == 1 && payload["bookmarks"].is_array()) {
                return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
            }
            let encoded = serde_json::to_vec(payload)
                .map_err(|_| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
            const MAX_BOOKMARKS_PUT_BODY_BYTES: usize = 1024 * 1024;
            if encoded.len() > MAX_BOOKMARKS_PUT_BODY_BYTES {
                return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
            }
            Some(encoded)
        }
        ("PUT", Some(ref payload)) if matches!(route, SKILLS | CONNECTORS | PRETOOL_RULES) => {
            let limit = valid_settings_put(route, payload).ok_or_else(|| DaemonClientError::new(DaemonErrorCode::InvalidInput))?;
            let encoded = encode_json_body(payload)?;
            if encoded.len() > limit {
                return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
            }
            Some(encoded)
        }
        ("PUT", Some(payload @ Value::Object(_))) => Some(encode_json_body(&payload)?),
        ("POST", Some(payload)) if valid_post(route, &payload) => {
            let encoded = encode_json_body(&payload)?;
            let small = matches!(route, "/v1/loops/toggle" | DECIDE | RUNTIME_CANCEL | BACKLOG_RELEASE | "/v1/team/invite" | "/v1/team/role" | "/v1/hooks/safety" | CONNECTOR_TEST);
            let limit = if small { 4096 } else { 64 * 1024 };
            if encoded.len() > limit {
                return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
            }
            Some(encoded)
        }
        _ => return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    };
    request_object_client_deadline(api, method, &request.route, body.as_deref(), schema, panel_deadline(route)).map(Value::Object)
}

#[cfg(test)]
mod tests {
    include!("panel_ipc/tests/estop.rs");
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

    fn ok_reply(body: &str) -> &'static str {
        Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        )
    }

    fn request(value: Value) -> PanelRequest {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn routes_slow_operations_and_only_concrete_approval_ids() {
        assert_eq!(panel_deadline("/v1/diagnostics/export").as_secs(), 15);
        assert_eq!(panel_deadline("/v1/worktrees/prune").as_secs(), 60);
        assert_eq!(panel_deadline("/v1/team/roster"), IO_DEADLINE);
        for path in [DECIDE, "/v1/approvals/apr-a%2fb/decide", "/v1/approvals/apr-x/../decide"] {
            assert!(!matches_route(DECIDE, path));
        }
        let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"ok":true}"#));
        let req = request(json!({"method":"POST","route":"/v1/approvals/apr-x/decide",
            "body":{"actor":"desktop","decision":"approve","revision":"r1","attemptId":"a1"}}));
        daemon_request(&api(port), req).unwrap();
        assert!(handle.join().unwrap().starts_with("POST /v1/approvals/apr-x/decide HTTP/1.1"));
        for path in [RUNTIME_CANCEL, "/v1/runtime-requests/x/cancel", "/v1/runtime-requests/apr-x/../cancel"] {
            assert!(!matches_route(RUNTIME_CANCEL, path));
        }
        let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"ok":true}"#));
        let req = request(json!({"method":"POST","route":"/v1/runtime-requests/apr-x/cancel",
            "body":{"reason":"operator_cancelled"}}));
        daemon_request(&api(port), req).unwrap();
        assert!(handle.join().unwrap().starts_with("POST /v1/runtime-requests/apr-x/cancel HTTP/1.1"));
    }

    #[test]
    fn peer_security_only_allows_card_actions() {
        let host = "/v1/peers/identity/host";
        assert!(valid_post(host, &json!({"action":"stage","peer_id":null})));
        assert!(!valid_post(host, &json!({"action":"rotate","peer_id":null})));
        assert!(!valid_post(host, &json!({"action":"discard","peer_id":null,"extra":true})));
        assert!(valid_post("/v1/peers/identity/revoke", &json!({"peer_id":"node","key_id":null})));
        assert!(!valid_post("/v1/peers/identity/pin", &json!({"peer_id":"node","public_key_hex":"bad"})));
    }

    #[test]
    fn reads_an_allowlisted_route_with_the_bearer() {
        let (port, handle) = serve_once(ok_reply(r#"{"available":true,"files":[]}"#));
        let reply = daemon_request(&api(port), request(json!({"method":"GET","route":"/v1/rag/contents"}))).unwrap();
        assert_eq!(reply["available"], true);
        let head = handle.join().unwrap();
        assert!(head.starts_with("GET /v1/rag/contents HTTP/1.1\r\n"));
        assert!(head.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
    }

    #[test]
    fn thread_proxy_is_local_only_and_pinned_to_one_route() {
        let payload = json!({"peer_id":"pc","source":"t3","thread_id":"chat"});
        assert!(valid_post(THREAD_PROXY, &payload));
        let mut send = payload.clone();
        send["client_request_id"] = json!("send-1");
        send["message"] = json!("follow up");
        assert!(valid_post(THREAD_PROXY, &send));
        send["mode"] = json!("steer");
        assert!(!valid_post(THREAD_PROXY, &send));
        assert!(!matches_route(THREAD_PROXY, "/v1/peers?scope=thread_send"));
        let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"messages":[]}"#));
        daemon_request(&api(port), request(json!({"method":"POST","route":THREAD_PROXY,"body":payload}))).unwrap();
        assert!(handle.join().unwrap().starts_with("POST /v1/peers?scope=thread_proxy HTTP/1.1"));
    }

    #[test]
    fn writes_a_loop_toggle_body() {
        let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"ok":true}"#));
        let body = json!({"method":"POST","route":"/v1/loops/toggle","body":{"id":"pr-sweep","enabled":false}});
        daemon_request(&api(port), request(body)).unwrap();
        let raw = handle.join().unwrap();
        assert!(raw.starts_with("POST /v1/loops/toggle HTTP/1.1\r\n"));
        assert!(
            raw.ends_with(r#"{"enabled":false,"id":"pr-sweep"}"#)
                || raw.ends_with(r#"{"id":"pr-sweep","enabled":false}"#)
        );
    }

    fn mcp_body() -> Value {
        json!({"name":"mcp-1","command":"npx","args":["-y","server"],"env":{},"targets":["claude","codex"]})
    }

    #[test]
    fn accepts_only_panel_post_shapes() {
        for (route, body) in [
            (
                "/v1/loops/toggle",
                json!({"id":"a","provider":null,"cadence":"*/5 * * * *"}),
            ),
            (
                "/v1/loops/toggle",
                json!({"id":"b","provider":"codex_api","cadence":"5m"}),
            ),
            ("/v1/mcp/servers", mcp_body()),
            ("/v1/providers/test", json!({"provider":"codex_api"})),
            ("/v1/providers/test", json!({"provider":"gemini"})),
            ("/v1/hooks/safety", json!({"master_disable_hooks":false,"enabled_by_id":{"pre_tool_safety_guard":true}})),
            ("/v1/hooks/guard-preview", json!({"matcherType":"command_regex","currentPolicy":[],"draftRule":{},"examples":[{}]})),
            ("/v1/hooks/guard-rules", json!({"draft":{"kind":"safety_rule","id":"r1"}})),
            (CONNECTOR_TEST, json!({})),
            ("/v1/diagnostics/export", json!({})),
            ("/v1/worktrees/prune", json!({"dry_run":true})),
            (BACKLOG_RELEASE, json!({"force":true})),
        ] {
            assert!(valid_post(route, &body));
            let mut extra = body;
            extra["unknown"] = json!(true);
            assert!(!valid_post(route, &extra));
        }
    }

    #[test]
    fn rejects_unsafe_panel_posts_before_connecting() {
        let api = api(unused_port());
        let reject = |route: &str, body: Value| {
            let req = request(json!({"method":"POST","route":route,"body":body}));
            assert_eq!(
                daemon_request(&api, req).unwrap_err().code,
                DaemonErrorCode::InvalidInput
            );
        };
        for body in [
            json!({}),
            json!({"dry_run":false}),
            json!({"dry_run":"true"}),
            json!({"dry_run":true,"force":true}),
        ] {
            reject("/v1/worktrees/prune", body);
        }
        for (key, value) in [
            ("name", json!("..")),
            ("name", json!("bad name")),
            ("command", json!("https://example.org")),
            ("command", json!("npx --flag")),
            ("args", json!([1])),
            ("args", json!(["x\n"])),
            ("env", json!({"KEY":"x"})),
            ("transport", json!("remote")),
            ("targets", json!(["codex"])),
            ("targets", json!(["claude", "claude"])),
            ("targets", json!(["claude", "antigravity"])),
            ("args", json!(["x".repeat(65536)])),
        ] {
            let mut body = mcp_body();
            body[key] = value;
            reject("/v1/mcp/servers", body);
        }
        for body in [
            json!({"id":"a"}),
            json!({"id":"a","enabled":1}),
            json!({"id":"a","prompt":"x"}),
            json!({"id":"a","provider":" "}),
            json!({"id":"a","cadence":"now"}),
        ] {
            reject("/v1/loops/toggle", body);
        }
        reject("/v1/providers/test", json!({"provider":"other"}));
        reject("/v1/providers/test", json!({"provider":"custom_byok"}));
        reject("/v1/hooks/safety", json!({"master_disable_hooks":"no","enabled_by_id":{"a":true}}));
        reject("/v1/hooks/safety", json!({"master_disable_hooks":false,"enabled_by_id":{"a":1}}));
        reject("/v1/hooks/guard-preview", json!({"matcherType":"glob","currentPolicy":[],"draftRule":{},"examples":[]}));
        reject("/v1/hooks/guard-rules", json!({"draft":{"kind":"safety_rule","id":"../x"}}));
        reject("/v1/diagnostics/export", json!({"redact":false}));
    }

    #[test]
    fn sends_policy_writes_and_updater_actions_with_json_bodies() {
        for (method, route) in [
            ("PUT", "/v1/rag/policy"),
            ("PUT", "/v1/context-policy"),
            ("POST", "/v1/updater/remove"),
            ("POST", "/v1/updater/restore"),
        ] {
            let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"ok":true}"#));
            let req = request(json!({"method":method, "route":route, "body":{}}));
            assert_eq!(daemon_request(&api(port), req).unwrap()["ok"], true);
            let raw = handle.join().unwrap();
            assert!(raw.starts_with(&format!("{method} {route} HTTP/1.1\r\n")));
            assert!(raw.ends_with("{}"));
        }
    }

    #[test]
    fn restarts_the_daemon_with_strict_bodies() {
        for (route, body) in [
            (RESTART_WHEN_IDLE, json!({})),
            (RESTART_WHEN_IDLE, json!({"deadline_s":120,"on_deadline":"reopen"})),
            (RESTART_CANCEL, json!({"request_id":"0a1b"})),
            (RESTART_FORCE, json!({"request_id":"0a1b","interrupt_running_work":true})),
        ] {
            let reply = r#"{"request_id":"0a1b","restart":{"state":"draining"}}"#;
            let (port, handle) = serve_once(ok_reply(reply).replacen("200 OK", "202 Accepted", 1).leak());
            let req = request(json!({"method":"POST","route":route,"body":body}));
            assert_eq!(daemon_request(&api(port), req).unwrap()["restart"]["state"], "draining");
            assert!(handle.join().unwrap().starts_with(&format!("POST {route} HTTP/1.1\r\n")));
        }
        for (route, body) in [
            (RESTART_WHEN_IDLE, json!({"deadline_s":5})),
            (RESTART_WHEN_IDLE, json!({"on_deadline":"now"})),
            (RESTART_WHEN_IDLE, json!({"force":true})),
            (RESTART_CANCEL, json!({})),
            (RESTART_FORCE, json!({"request_id":"0a1b"})),
            (RESTART_FORCE, json!({"request_id":"0a1b","interrupt_running_work":false})),
        ] {
            let req = request(json!({"method":"POST","route":route,"body":body}));
            assert_eq!(daemon_request(&api(unused_port()), req).unwrap_err().code, DaemonErrorCode::InvalidInput);
        }
    }

    #[test]
    fn removes_one_worktree_and_saves_agent_memory_with_cas() {
        let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"worktree":{"id":"wt-1","removed":true}}"#));
        let reply = daemon_request(&api(port), request(json!({"method":"DELETE","route":"/v1/worktrees/wt-1"}))).unwrap();
        assert_eq!(reply["worktree"]["removed"], true);
        assert!(handle.join().unwrap().starts_with("DELETE /v1/worktrees/wt-1 HTTP/1.1\r\n"));
        for body in [json!({"content":"x","create_only":true}), json!({"content":"x","expected_sha256":"a".repeat(64)})] {
            let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"ok":true}"#));
            let req = request(json!({"method":"PUT","route":"/v1/memory-files/global__agent__agent-a","body":body}));
            assert_eq!(daemon_request(&api(port), req).unwrap()["ok"], true);
            assert!(handle.join().unwrap().starts_with("PUT /v1/memory-files/global__agent__agent-a HTTP/1.1\r\n"));
        }
        for path in ["/v1/worktrees/prune", "/v1/worktrees/.q-a", "/v1/worktrees/a/b", "/v1/worktrees/"] {
            assert!(!matches_route(WORKTREE, path), "{path}");
        }
        for path in ["/v1/memory-files/global__shared", "/v1/memory-files/global__agent__A", "/v1/memory-files/global__agent__a__b"] {
            assert!(!matches_route(AGENT_MEMORY, path), "{path}");
        }
    }

    #[test]
    fn rejects_unlisted_routes_and_body_mismatches_before_connecting() {
        // Nothing listens on the port: every case must fail validation before connecting.
        let cases = [
            json!({"method":"PUT","route":"/v1/rag/policy"}),
            json!({"method":"PUT","route":"/v1/context-policy","body":[]}),
            json!({"method":"PUT","route":"/v1/updater/remove","body":{}}),
            json!({"method":"GET","route":"/v1/updater/restore"}),
            json!({"method":"GET","route":"/v1/secrets/pending"}),
            json!({"method":"DELETE","route":"/v1/loops/catalog"}),
            json!({"method":"GET","route":"/v1/rag/contents?refresh=1"}),
            json!({"method":"GET","route":"/v1/loops/catalog","body":{}}),
            json!({"method":"POST","route":"/v1/loops/toggle"}),
            json!({"method":"POST","route":"/v1/loops/toggle","body":[1]}),
            json!({"method":"PUT","route":"/v1/grants","body":{"content":"x"}}),
            json!({"method":"POST","route":"/v1/approvals/apr-x/../decide","body":{}}),
            json!({"method":"POST","route":"/v1/runtime-requests/apr-x/cancel","body":{"reason":"expired"}}),
            json!({"method":"POST","route":"/v1/runtime-requests/apr-x/consume","body":{}}),
            json!({"method":"POST","route":"/v1/runtime-requests","body":{}}),
            json!({"method":"PUT","route":"/v1/backlog/bookmarks","body":{}}),
            json!({"method":"POST","route":"/v1/backlog/BL-0001/release","body":{"force":false}}),
            json!({"method":"POST","route":"/v1/backlog/BL-0001/release","body":{"lease_id":"x"}}),
            json!({"method":"POST","route":"/v1/backlog/../release","body":{"force":true}}),
            json!({"method":"POST","route":"/v1/backlog/BL-0001/claim","body":{"worker_id":"w"}}),
            json!({"method":"POST","route":"/v1/worktrees/prune"}),
            json!({"method":"DELETE","route":"/v1/worktrees/wt-1","body":{}}),
            json!({"method":"DELETE","route":"/v1/worktrees/wt-1?force=true"}),
            json!({"method":"DELETE","route":"/v1/worktrees/prune"}),
            json!({"method":"PUT","route":"/v1/memory-files/global__agent__a","body":{"content":"x"}}),
            json!({"method":"PUT","route":"/v1/memory-files/global__agent__a","body":{"content":"x","create_only":false}}),
            json!({"method":"PUT","route":"/v1/memory-files/global__agent__a","body":{"content":"x","expected_sha256":"zz"}}),
            json!({"method":"PUT","route":"/v1/memory-files/global__agent__a","body":{"content":"x".repeat(32 * 1024 + 1),"create_only":true}}),
            json!({"method":"PUT","route":"/v1/memory-files/project__p__shared","body":{"content":"x","create_only":true}}),
            json!({"method":"POST","route":"/v1/connectors/a/test","body":{"force":true}}),
        ];
        for case in cases {
            let err = daemon_request(&api(unused_port()), request(case)).unwrap_err();
            assert_eq!(err.code, DaemonErrorCode::InvalidInput);
        }
        assert!(serde_json::from_value::<PanelRequest>(json!({"method":"GET","route":"/v1/backlog","x":1})).is_err());
    }

    #[test]
    fn reads_and_saves_panel_settings_with_strict_bodies() {
        use settings_put::tests::{connector_entry, rule_entry};
        let skill = json!({"id":"skill-a","name":"a","path":".agents/skills/a/SKILL.md","triggerDescription":"A","enabled":true});
        for route in [SKILLS, CONNECTORS, PRETOOL_RULES] {
            let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"rules":[],"connectors":[]}"#));
            daemon_request(&api(port), request(json!({"method":"GET","route":route}))).unwrap();
            assert!(handle.join().unwrap().starts_with(&format!("GET {route} HTTP/1.1\r\n")));
        }
        for (route, body) in [
            (SKILLS, json!({"skills":[skill]})),
            (CONNECTORS, json!({"connectors":[connector_entry()]})),
            (CONNECTORS, json!({"connectors":[]})),
            (PRETOOL_RULES, json!({"rules":[rule_entry()]})),
        ] {
            let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"ok":true}"#));
            let req = request(json!({"method":"PUT","route":route,"body":body}));
            assert_eq!(daemon_request(&api(port), req).unwrap()["ok"], true);
            let raw = handle.join().unwrap();
            assert!(raw.starts_with(&format!("PUT {route} HTTP/1.1\r\n")));
            assert!(raw.ends_with(&serde_json::to_string(&body).unwrap()));
        }
        let mut unsafe_skill = skill.clone();
        unsafe_skill["path"] = json!("../SKILL.md");
        let mut no_redact = connector_entry();
        no_redact["redactPayloads"] = json!(false);
        let mut bad_action = rule_entry();
        bad_action["action"] = json!("allow");
        let cases = [
            (SKILLS, json!({"skills":[unsafe_skill]})),
            (SKILLS, json!({"skills":[skill,skill]})),
            (CONNECTORS, json!({"connectors":[no_redact]})),
            (CONNECTORS, json!({"connectors":[connector_entry(), connector_entry()]})),
            (CONNECTORS, json!({"connectors":[connector_entry()],"extra":true})),
            (CONNECTORS, json!({"rules":[]})),
            (CONNECTORS, json!({"connectors":vec![json!({}); settings_put::MAX_CONNECTORS + 1]})),
            (PRETOOL_RULES, json!({"rules":[bad_action]})),
            (PRETOOL_RULES, json!({"rules":[rule_entry(), rule_entry()]})),
            (PRETOOL_RULES, json!({"connectors":[]})),
            (PRETOOL_RULES, json!([rule_entry()])),
        ];
        for (route, body) in cases {
            let err = daemon_request(&api(unused_port()), request(json!({"method":"PUT","route":route,"body":body}))).unwrap_err();
            assert_eq!(err.code, DaemonErrorCode::InvalidInput, "{route}");
        }
    }

    #[test]
    fn updates_an_incident_by_number_with_a_known_status_only() {
        let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"incident":{}}"#));
        let patch = |id: &str, body: Value| request(json!({"method":"PATCH","route":format!("/v1/schedules/incidents/{id}"),"body":body}));
        daemon_request(&api(port), patch("7", json!({"status":"resolved"}))).unwrap();
        assert!(handle.join().unwrap().starts_with("PATCH /v1/schedules/incidents/7 HTTP/1.1"));
        for (id, body) in [
            ("7", json!({"status":"open"})),
            ("7", json!({"status":"resolved","note":"x"})),
            ("0", json!({"status":"resolved"})),
            ("+7", json!({"status":"resolved"})),
            ("7/../8", json!({"status":"resolved"})),
        ] {
            let err = daemon_request(&api(unused_port()), patch(id, body)).unwrap_err();
            assert_eq!(err.code, DaemonErrorCode::InvalidInput, "{id}");
        }
    }

    #[test]
    fn instantiates_a_blueprint_with_slot_values_only() {
        let route = "/v1/schedules/blueprints/morning-review-digest/instantiate";
        assert!(matches_route(BLUEPRINT_INSTANTIATE, route));
        assert!(!matches_route(BLUEPRINT_INSTANTIATE, "/v1/schedules/blueprints/../instantiate"));
        let ok = serde_json::json!({"client_request_id": "blueprint-1", "values": {"time": "07:05", "days": ["mon"]}});
        assert!(valid_post(BLUEPRINT_INSTANTIATE, &ok));
        for bad in [
            serde_json::json!({"client_request_id": "blueprint-1", "values": {}, "status": "active"}),
            serde_json::json!({"client_request_id": "blueprint-1", "values": {"days": [1]}}),
            serde_json::json!({"values": {}}),
        ] {
            assert!(!valid_post(BLUEPRINT_INSTANTIATE, &bad), "{bad}");
        }
    }
}
