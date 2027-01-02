fn refused(port: u16, value: Value) {
    let error = daemon_request(&api(port), request(value.clone())).unwrap_err();
    assert_eq!(error.code, DaemonErrorCode::InvalidInput, "{value}");
}

fn memory_entry() -> Value {
    json!({"key":"build-command","category":"build","content":"cargo test\n--locked"})
}

#[test]
fn colab_and_cockpit_requests_reach_the_daemon_unchanged() {
    let memories = "/v1/projects/app_1-x/memory";
    let full = json!({"key":"k","category":"lesson","content":"c","evidence_ref":"pr-1",
        "commit_sha":"a".repeat(40),"pinned":true});
    for (method, route, body) in [
        ("GET", "/v1/colab/status", None),
        ("POST", "/v1/colab/start", Some(json!({"tier":"a100"}))),
        ("POST", "/v1/colab/stop", None),
        ("PATCH", "/v1/colab/settings", Some(json!({"always_active":false}))),
        ("GET", "/v1/live", None),
        ("GET", "/v1/local-llm/status", None),
        ("GET", memories, None),
        ("POST", memories, Some(memory_entry())),
        ("POST", memories, Some(full)),
        ("DELETE", "/v1/projects/app/memory/mem_0123456789abcdef01234567", None),
    ] {
        // The local model probe and project memory answer without a schema version.
        let reply = if route.starts_with("/v1/projects/") || route.starts_with("/v1/local-llm/") {
            r#"{"ok":true}"#
        } else {
            r#"{"schema_version":1,"ok":true}"#
        };
        let (port, handle) = serve_once(ok_reply(reply));
        daemon_request(&api(port), request(json!({"method":method,"route":route,"body":body}))).unwrap();
        let sent = handle.join().unwrap();
        assert!(sent.starts_with(&format!("{method} {route} HTTP/1.1\r\n")), "{sent}");
        match body {
            Some(body) => assert!(sent.ends_with(&serde_json::to_string(&body).unwrap()), "{sent}"),
            None => assert!(sent.ends_with("\r\n\r\n"), "{sent}"),
        }
    }
    assert_eq!(panel_deadline("/v1/colab/start").as_secs(), 15);
    assert!(panel_deadline("/v1/live") > std::time::Duration::from_secs(5));
    assert!(panel_deadline("/v1/local-llm/status") > std::time::Duration::from_secs(5));
}

#[test]
fn project_memory_paths_reject_traversal_and_injection() {
    let port = unused_port();
    let long = format!("/v1/projects/{}/memory", "a".repeat(65));
    for route in [
        "/v1/projects/{id}/memory",
        "/v1/projects//memory",
        "/v1/projects/../memory",
        "/v1/projects/./memory",
        "/v1/projects/%2e%2e/memory",
        "/v1/projects/a%2fb/memory",
        "/v1/projects/a/b/memory",
        "/v1/projects/a\\b/memory",
        "/v1/projects/App/memory",
        "/v1/projects/con/memory",
        "/v1/projects/lpt1/memory",
        "/v1/projects/_app/memory",
        "/v1/projects/a b/memory",
        "/v1/projects/app?x=1/memory",
        "/v1/projects/app#/memory",
        "/v1/projects/app\r\nHost: x/memory",
        "/v1/projects/app/memory?q=a",
        "/v1/projects/app/memory/",
        "/v1/projects/app/rules",
        "/v1/projects/app",
        long.as_str(),
    ] {
        for method in ["GET", "DELETE"] {
            refused(port, json!({"method":method,"route":route}));
        }
        refused(port, json!({"method":"POST","route":route,"body":memory_entry()}));
    }
    for route in [
        // The collection has no delete, and an entry has no read or write here.
        "/v1/projects/app/memory",
        "/v1/projects/app/memory/",
        "/v1/projects/app/memory/..",
        "/v1/projects/app/memory/%2e%2e",
        "/v1/projects/app/memory/{memory_id}",
        "/v1/projects/app/memory/mem_1?x=1",
        "/v1/projects/app/memory/mem_1/more",
        "/v1/projects/app/memory/../rules",
    ] {
        refused(port, json!({"method":"DELETE","route":route}));
    }
    for method in ["GET", "POST", "PATCH", "PUT"] {
        refused(port, json!({"method":method,"route":"/v1/projects/app/memory/mem_1","body":memory_entry()}));
        refused(port, json!({"method":method,"route":"/v1/projects/app/memory/mem_1"}));
    }
    refused(port, json!({"method":"DELETE","route":"/v1/projects/app/memory/mem_1","body":{}}));
}

#[test]
fn colab_and_memory_writes_reject_anything_the_window_does_not_send() {
    let port = unused_port();
    let memories = "/v1/projects/app/memory";
    let with = |key: &str, value: Value| {
        let mut body = memory_entry();
        body[key] = value;
        body
    };
    for (method, route, body) in [
        ("POST", "/v1/colab/start", json!({})),
        ("POST", "/v1/colab/start", json!({"tier":"tpu"})),
        ("POST", "/v1/colab/start", json!({"tier":"t4","project":"other"})),
        ("POST", "/v1/colab/stop", json!({})),
        ("POST", "/v1/colab/stop", json!({"runtime_id":"r","lease_id":"l"})),
        ("POST", "/v1/colab/stop", json!({"verify_only":true})),
        ("PATCH", "/v1/colab/settings", json!({})),
        ("PATCH", "/v1/colab/settings", json!({"always_active":"yes"})),
        ("PATCH", "/v1/colab/settings", json!({"daily_cu_cap":1000})),
        ("PATCH", "/v1/colab/settings", json!({"always_active":true,"daily_cu_cap":1000})),
        ("POST", "/v1/colab/status", json!({})),
        ("POST", "/v1/live", json!({})),
        ("POST", "/v1/local-llm/status", json!({})),
        ("POST", memories, json!({"key":"k","category":"build"})),
        ("POST", memories, with("key", json!(" "))),
        ("POST", memories, with("key", json!("a\nb"))),
        ("POST", memories, with("key", json!("k".repeat(129)))),
        ("POST", memories, with("category", json!("secret"))),
        ("POST", memories, with("content", json!("x".repeat(4097)))),
        ("POST", memories, with("content", json!("a\u{0}b"))),
        ("POST", memories, with("evidence_ref", json!(""))),
        ("POST", memories, with("commit_sha", json!("abc"))),
        ("POST", memories, with("pinned", json!(null))),
        ("POST", memories, with("id", json!("mem_1"))),
    ] {
        refused(port, json!({"method":method,"route":route,"body":body}));
    }
    for (method, route) in [
        ("POST", "/v1/colab/start"),
        ("PATCH", "/v1/colab/settings"),
        ("POST", memories),
        ("DELETE", "/v1/colab/status"),
        ("GET", "/v1/colab/stop"),
        ("GET", "/v1/colab/status?project=x"),
        ("GET", "/v1/live?view=full"),
        ("GET", "/v1/local-llm/status/"),
        ("POST", "/v1/colab/clear-lock"),
        ("POST", "/v1/local-llm/start"),
    ] {
        refused(port, json!({"method":method,"route":route}));
    }
}
