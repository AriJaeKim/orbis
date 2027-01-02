include!("tests/estop.rs");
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

include!("tests/thread_proxy.rs");
include!("tests/onboarding.rs");
include!("tests/cockpit.rs");

#[test]
fn onboarding_refusals_only_forward_identifier_subjects() {
    let subjects = [
        "peer-12", "policy:Desk_1.v2", &"a".repeat(64), "/var/tmp/secret.key", r"C:\secret",
        "private details", "user@example.org", "", "..", &"a".repeat(65),
    ];
    let blockers: Vec<_> = subjects.iter()
        .map(|subject| json!({"code":"blocked","subject":subject})).collect();
    let reply = setup_reply("422 Unprocessable Entity", &json!({"blockers":blockers}).to_string()).unwrap();
    let mut expected = blockers;
    expected[3..].fill(json!({"code":"blocked"}));
    assert_eq!(reply["onboarding_refusal"]["body"]["blockers"], json!(expected));
}

#[test]
fn onboarding_model_subjects_require_one_bounded_identifier_pair() {
    let code = "model_not_advertised";
    let subjects = [
        "provider/model-v1.2", &format!("p/{}", "m".repeat(62)),
        "/model", "provider/", "../model", "provider/..", "a/b/c", "a//b",
        r"dir\file/model", "provider/a b", "provider/a..b", "C:/file", &format!("p/{}", "m".repeat(63)),
    ];
    let mut blockers: Vec<_> = subjects.iter()
        .map(|subject| json!({"code":code,"subject":subject})).collect();
    let body = json!({"blockers":blockers}).to_string();
    let reply = setup_reply("422 Unprocessable Entity", &body).unwrap();
    blockers[2..].fill(json!({"code":code}));
    assert_eq!(reply["onboarding_refusal"]["body"]["blockers"], json!(blockers));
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
        ("command", json!(format!("{}://{}", "https", "example.org"))),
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

#[test]
fn glasses_route_returns_only_changes_and_never_forwards_the_baseline() {
    let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"activeStreams":3,"providers":[],
        "nextApprovalAlert":"private body","approvalsVerified":true,"token":"private token"}"#));
    let reply = daemon_request(&api(port), request(json!({
        "method":"GET","route":"/v1/glasses/hud",
        "previous_hud":{"streams":3,"ram":null,"disk":null,"Claude":null,"Codex":null,"Gemini":null}
    }))).unwrap();
    assert_eq!(reply, json!({"pending":true}));
    let sent = handle.join().unwrap();
    assert!(sent.starts_with("GET /v1/glasses/hud HTTP/1.1"));
    assert!(!sent.contains("streams"));
}
