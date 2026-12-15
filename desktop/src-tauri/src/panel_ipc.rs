//! Tauri IPC bridge for the desktop Panels and Schedules views. A panel names one exact `(method, route)`
//! pair from `PANEL_ROUTES`; anything else is rejected before a socket opens. The request goes through the
//! loopback-only, bearer-authenticated `daemon_client`, so the window never holds the credential.
//!
//! Fail-closed: an unlisted route, a body on a read, a missing body on a write or any daemon failure returns a
//! `DaemonClientError` with a fixed code. Errors never carry request text, reply text or the token.

use serde_json::Value;

use crate::daemon_client::{
    encode_json_body, request_object_client_deadline, DIAGNOSTICS_IO_DEADLINE, IO_DEADLINE, DaemonClientError, DaemonErrorCode, LocalApi,
};

const DECIDE: &str = "/v1/approvals/{id}/decide";

fn panel_deadline(route: &str) -> std::time::Duration {
    match route {
        "/v1/diagnostics/export" => DIAGNOSTICS_IO_DEADLINE,
        "/v1/worktrees/prune" => std::time::Duration::from_secs(60),
        _ => IO_DEADLINE,
    }
}

fn matches_route(pattern: &str, route: &str) -> bool {
    if pattern != DECIDE {
        return pattern == route;
    }
    route.strip_prefix("/v1/approvals/").and_then(|s| s.strip_suffix("/decide"))
        .is_some_and(|id| id.starts_with("apr-") && id.len() > 4 && valid_identifier(id))
}

/// Every route a desktop panel may reach, with whether the reply stamps `schema_version`.
pub const PANEL_ROUTES: &[(&str, &str, bool)] = &[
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
    ("GET", "/v1/providers/auth", true),
    ("GET", "/v1/backlog", false),
    ("GET", "/v1/approvals", true),
    ("POST", DECIDE, true),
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
    ("POST", "/v1/diagnostics/export", true),
    ("GET", "/v1/token-economics", true),
    ("POST", "/v1/worktrees/prune", false),
    ("GET", "/v1/file-policy", false),
    ("GET", "/v1/grants", true),
    ("GET", "/v1/hook-timers", true),
    ("GET", "/v1/custom-scripts", true),
    ("GET", "/v1/custom-scripts/config", true),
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

fn valid_post(route: &str, payload: &Value) -> bool {
    let Some(body) = payload.as_object() else { return false };
    let fields = |keys: &[&str]| body.len() == keys.len() && keys.iter().all(|key| {
        payload[*key].as_str().is_some_and(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
    });
    match route {
        DECIDE => fields(&["decision", "revision", "attemptId", "actor"])
            && matches!(payload["decision"].as_str(), Some("approve" | "reject"))
            && payload["actor"] == "desktop",
        "/v1/team/invite" => fields(&["name", "handle", "role"]),
        "/v1/team/role" => fields(&["id", "role"]),
        "/v1/loops/toggle" => valid_loop_change(body),
        "/v1/mcp/servers" => valid_mcp_add(body),
        "/v1/providers/test" => payload == &serde_json::json!({"provider": "codex_api"}),
        "/v1/diagnostics/export" | "/v1/updater/remove" | "/v1/updater/restore" => body.is_empty(),
        "/v1/worktrees/prune" => payload == &serde_json::json!({"dry_run": true}),
        _ => false,
    }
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
        ("GET", None) => None,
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
        ("PUT", Some(payload @ Value::Object(_))) => Some(encode_json_body(&payload)?),
        ("POST", Some(payload)) if valid_post(route, &payload) => {
            let encoded = encode_json_body(&payload)?;
            let limit = if matches!(route, "/v1/loops/toggle" | DECIDE | "/v1/team/invite" | "/v1/team/role") { 4096 } else { 64 * 1024 };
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
            ("/v1/diagnostics/export", json!({})),
            ("/v1/worktrees/prune", json!({"dry_run":true})),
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
            json!({"method":"PUT","route":"/v1/backlog/bookmarks","body":{}}),
            json!({"method":"POST","route":"/v1/worktrees/prune"}),
        ];
        for case in cases {
            let err = daemon_request(&api(unused_port()), request(case)).unwrap_err();
            assert_eq!(err.code, DaemonErrorCode::InvalidInput);
        }
        assert!(serde_json::from_value::<PanelRequest>(json!({"method":"GET","route":"/v1/backlog","x":1})).is_err());
    }
}
