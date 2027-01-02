fn status() -> Value {
    json!({
        "weekly_pct": 45.1, "weekly_elapsed_pct": 14.1, "session_pct": 42.0,
        "level": "over", "pace_line": "weekly over even pace", "pid": 4242,
        "updated_at": "2026-12-05T20:42:00+00:00", "error": null,
        "token": "0123456789abcdef0123456789abcdef",
        "nested": {"Authorization": "Bearer x", "github_token": "y", "keep": 1},
    })
}
fn providers() -> Value {
    json!({"anthropic": {"api_key_env": "ANTHROPIC_API_KEY", "api_key_present": true,
            "api_key": concat!("sk-ant-", "should-never-appear"), "enabled": true}})
}

fn get(path: &str, extra: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}\r\n").into_bytes()
}
fn send(raw: &[u8]) -> Response {
    let (s, p) = (status(), providers());
    route(
        raw,
        &Snapshot {
            status: &s.into(),
            providers: &p,
        },
    )
}
fn body(r: &Response) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}
fn code(r: &Response) -> String {
    body(r)["error"]["code"].as_str().unwrap().to_owned()
}

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
fn bearer() -> BearerToken {
    BearerToken::new(TOKEN).unwrap()
}
fn send_auth(raw: &[u8]) -> Response {
    let (s, p) = (status(), providers());
    route_with_auth(
        raw,
        &Snapshot {
            status: &s.into(),
            providers: &p,
        },
        Some(&bearer()),
    )
}
fn auth(value: &str) -> String {
    format!("Authorization: {value}\r\n")
}
fn assert_unauthorized(r: &Response, ctx: &str) {
    assert_eq!(r.status, 401, "{ctx}");
    assert_eq!(r.header("www-authenticate"), Some("Bearer"), "{ctx}");
    assert_eq!(r.header("cache-control"), Some("no-store"), "{ctx}");
    assert!(r.header("etag").is_none(), "{ctx}");
    assert_eq!(
        body(r),
        json!({"schema_version": 1, "error": {"code": "unauthorized"}}),
        "{ctx}"
    );
    assert!(
        r.to_bytes().starts_with(b"HTTP/1.1 401 Unauthorized\r\n"),
        "{ctx}"
    );
}

// ---- /v1/ready ----
fn at(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}
const NOW: &str = "2026-12-05T21:00:00+00:00";
fn ready_at(st: &Value, raw: &[u8], token: Option<&BearerToken>) -> Response {
    let p = providers();
    route_at(
        raw,
        &Snapshot {
            status: &st.clone().into(),
            providers: &p,
        },
        token,
        at(NOW),
    )
}
fn ready_get(query: &str) -> Vec<u8> {
    get(
        &format!("/v1/ready{query}"),
        &auth(&format!("Bearer {TOKEN}")),
    )
}
fn ready_status(snapshot_at: Value) -> Value {
    // A heartbeat from this very second: readiness must ignore it.
    json!({"updated_at": NOW, "pid": 4242, "snapshot_at": snapshot_at})
}

// ---- /v1/threads and /v1/delegates ----
fn post(path: &str, extra: &str, body_bytes: &[u8]) -> Vec<u8> {
    json_request("POST", path, extra, body_bytes)
}

fn json_request(method: &str, path: &str, extra: &str, body_bytes: &[u8]) -> Vec<u8> {
    let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n",
            body_bytes.len()
        )
        .into_bytes();
    req.extend_from_slice(body_bytes);
    req
}

fn session_harness() -> (
    std::path::PathBuf,
    SessionService,
    std::sync::Arc<crate::runner::StubAgentRunner>,
) {
    let root = crate::storage::tests::temp_root("fw-http-sessions");
    let store = crate::threads::ThreadStore::open(&root).unwrap();
    let stub = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
    let svc = SessionService::new(store, stub.clone());
    (root, svc, stub)
}

fn send_session(svc: Option<&SessionService>, raw: &[u8]) -> Response {
    let (s, p) = (dispatch_status(30., 30., 30.), providers());
    route_with_sessions(
        raw,
        &Snapshot {
            status: &s.into(),
            providers: &p,
        },
        svc,
        Some(&bearer()),
        at(NOW),
    )
}

// ---- /v1/worktrees ----
fn delete_req(path: &str, extra: &str) -> Vec<u8> {
    format!("DELETE {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}\r\n").into_bytes()
}

fn send_worktree(wt: Option<&WorktreeService>, raw: &[u8]) -> Response {
    let (s, p) = (status(), providers());
    route_with_services(
        raw,
        &Snapshot {
            status: &s.into(),
            providers: &p,
        },
        None,
        wt,
        Some(&bearer()),
        at(NOW),
    )
}

// ---- POST /v1/dispatch/evaluate ----
fn dispatch_status(claude_5h: f64, codex_5h: f64, agy_5h: f64) -> Value {
    json!({
        "snapshot_at": NOW,
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-05T20:58:00+00:00",
                "five_hour": { "pct": claude_5h },
                "seven_day": { "pct": 30.0 }
            },
            "codex": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-05T20:58:00+00:00",
                "five_hour": { "pct": codex_5h, "window_min": 300 },
                "weekly": { "pct": 25.0, "window_min": 10080 }
            },
            "gemini": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-05T20:58:00+00:00",
                "primary": { "pct": agy_5h, "window_min": 300 },
                "secondary": { "pct": 20.0, "window_min": 10080 }
            }
        }
    })
}

fn send_dispatch(st: &Value, prov: &Value, raw: &[u8]) -> Response {
    let (dir, svc, _) = session_harness();
    route_full(
        raw,
        &Snapshot {
            status: &st.clone().into(),
            providers: prov,
        },
        RouteServices {
            sessions: Some(&svc),
            auto_policy: Some(&AutoPolicyStore::new(&dir)),
            live_services: Some(&delegate_guards::healthy()),
            ..Default::default()
        },
        Some(&bearer()),
        &T3QuotaConfig::default(),
        at(NOW),
    )
}
