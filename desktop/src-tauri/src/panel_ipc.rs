//! Tauri IPC bridge for the desktop Panels and Schedules views. A panel names one exact `(method, route)`
//! pair from `PANEL_ROUTES`; anything else is rejected before a socket opens. The request goes through the
//! loopback-only, bearer-authenticated `daemon_client`, so the window never holds the credential.
//!
//! Fail-closed: an unlisted route, a body on a read, a missing body on a write or any daemon failure returns a
//! `DaemonClientError` with a fixed code. Errors never carry request text, reply text or the token. Setup routes
//! instead return a checked refusal (see `onboarding`), because its stage says whether anything was changed.

use serde_json::Value;

mod cockpit;
mod estop;
mod hud;
mod settings_put;
mod monitoring;
mod onboarding;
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
        _ if onboarding::owns(route) => onboarding::DEADLINE,
        _ => cockpit::deadline(route).unwrap_or(IO_DEADLINE),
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
    if matches!(pattern, cockpit::MEMORIES | cockpit::MEMORY) { return cockpit::project_route(pattern, route); }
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
    ("GET", "/v1/telemetry/resources", true),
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
    // "Set up this computer". The readiness view is the only query allowed on the peers read.
    ("GET", onboarding::DISCOVER, true),
    ("POST", onboarding::PLAN, true),
    ("POST", onboarding::APPLY, true),
    ("POST", onboarding::VERIFY, true),
    ("POST", onboarding::MODEL_PROBE, false),
    ("GET", onboarding::READINESS, true),
    // The Colab card, the Home cockpit reads and one project's memory.
    ("GET", cockpit::COLAB_STATUS, true),
    ("POST", cockpit::COLAB_START, true),
    ("POST", cockpit::COLAB_STOP, true),
    ("PATCH", cockpit::COLAB_SETTINGS, true),
    ("GET", cockpit::LIVE, true),
    ("GET", cockpit::LOCAL_LLM_STATUS, false),
    ("GET", cockpit::MEMORIES, false),
    ("POST", cockpit::MEMORIES, false),
    ("DELETE", cockpit::MEMORY, false),
];

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelRequest {
    pub method: String,
    pub route: String,
    #[serde(default)]
    pub body: Option<Value>,
    #[serde(default)]
    pub previous_hud: Option<Value>,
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
        cockpit::COLAB_START => cockpit::start(payload),
        cockpit::MEMORIES => cockpit::new_memory(payload),
        _ => onboarding::valid_post(route, payload),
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
    if route == hud::ROUTE {
        if request.body.is_some() {
            return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
        }
        return hud::read(api, request.previous_hud.as_ref());
    }
    if request.previous_hud.is_some() {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    let mut target = request.route;
    let body = match (method, request.body) {
        ("DELETE", payload) if route == LOCAL_ESTOP => {
            target.push('?');
            target.push_str(&estop::resume_query(payload)?);
            None
        }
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
        ("PATCH", Some(ref payload)) if route == cockpit::COLAB_SETTINGS && cockpit::settings_patch(payload) => {
            Some(encode_json_body(payload)?)
        }
        ("GET" | "DELETE", None) => None,
        // The card's bodyless stop: the daemon picks the runtime. Its targeted and verify forms stay closed.
        ("POST", None) if route == cockpit::COLAB_STOP => None,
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
            let limit = match route {
                cockpit::MEMORIES => cockpit::MAX_MEMORY_BODY_BYTES,
                _ if small => 4096,
                _ => 64 * 1024,
            };
            if encoded.len() > limit {
                return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
            }
            Some(encoded)
        }
        _ => return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput)),
    };
    if onboarding::owns(route) {
        return onboarding::send(api, method, &target, body.as_deref(), schema, panel_deadline(route));
    }
    request_object_client_deadline(api, method, &target, body.as_deref(), schema, panel_deadline(route)).map(Value::Object)
}

#[cfg(test)]
mod tests;
