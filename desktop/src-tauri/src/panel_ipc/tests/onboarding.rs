fn setup() -> Value {
    json!({"schema_version":1,"role":"receive_read_only",
        "runners":[{"provider":"claude","instance":"claude-main","models":["model-a"]}],
        "projects":[{"root":"app","repo":"github.com/example/app","preferred_id":"app","name":"App"}],
        "incoming":{"allow":true,"senders":["studio"],"providers":["claude"],"roots":["app"],"portable":false,"schedules":false}})
}

fn setup_posts() -> [(&'static str, Value); 4] {
    [
        ("/v1/onboarding/plan", setup()),
        ("/v1/onboarding/apply", json!({"desired":setup(),"plan_hash":"a".repeat(64),"client_request_id":"setup-1"})),
        ("/v1/onboarding/verify", json!({"dry_run":true,"target_node":"studio","repo":"github.com/example/app",
            "parent_thread_id":"t1","provider":"claude","model":"model-a","task_kind":"research","permission_mode":"read_only"})),
        ("/v1/models/probe", json!({"provider_id":"claude","model_id":"model-a"})),
    ]
}

#[test]
fn setup_routes_reach_the_daemon_unchanged() {
    for route in ["/v1/onboarding/discover", "/v1/peers?view=readiness"] {
        let (port, handle) = serve_once(ok_reply(r#"{"schema_version":1,"peers":[]}"#));
        daemon_request(&api(port), request(json!({"method":"GET","route":route}))).unwrap();
        assert!(handle.join().unwrap().starts_with(&format!("GET {route} HTTP/1.1\r\n")));
        assert_eq!(panel_deadline(route).as_secs(), 30);
    }
    for (route, body) in setup_posts() {
        // The model probe answers without a schema version.
        let reply = if route == "/v1/models/probe" { r#"{"ok":true}"# } else { r#"{"schema_version":1}"# };
        let (port, handle) = serve_once(ok_reply(reply));
        daemon_request(&api(port), request(json!({"method":"POST","route":route,"body":body}))).unwrap();
        let raw = handle.join().unwrap();
        assert!(raw.starts_with(&format!("POST {route} HTTP/1.1\r\n")));
        assert!(raw.ends_with(&serde_json::to_string(&body).unwrap()));
        assert_eq!(panel_deadline(route).as_secs(), 30);
    }
    for body in [json!({"schema_version":1,"role":"local_only"}), json!({"schema_version":1,"role":"send_only","incoming":{"allow":false}})] {
        assert!(valid_post("/v1/onboarding/plan", &body), "{body}");
    }
    assert!(valid_post("/v1/models/probe", &json!({"provider_id":"claude"})));
}

#[test]
fn setup_rejects_other_paths_queries_methods_and_bodies() {
    let refused = |req: Value| {
        let shown = req.to_string();
        let err = daemon_request(&api(unused_port()), request(req)).unwrap_err();
        assert_eq!(err.code, DaemonErrorCode::InvalidInput, "{shown}");
    };
    for route in [
        "/v1/onboarding", "/v1/onboarding/", "/v1/onboarding/policy", "/v1/onboarding/discover/",
        "/v1/onboarding/discover?refresh=1", "/v1/onboarding/../peers", "/v1/onboarding/plan",
        "/v1/peers", "/v1/peers?", "/v1/peers?view=", "/v1/peers?view=raw", "/v1/peers?view=readiness&x=1",
        "/v1/peers?x=1&view=readiness", "/v1/peers?view=readiness#a", "/v1/peers?view=Readiness",
        "/v1/peers?scope=handoff_preflight", "/v1/models/probe",
    ] {
        refused(json!({"method":"GET","route":route}));
    }
    refused(json!({"method":"GET","route":"/v1/onboarding/discover","body":{}}));
    refused(json!({"method":"POST","route":"/v1/onboarding/discover","body":{}}));
    refused(json!({"method":"POST","route":"/v1/peers?view=readiness","body":{}}));
    for (route, body) in setup_posts() {
        refused(json!({"method":"POST","route":route}));
        refused(json!({"method":"PUT","route":route,"body":body}));
        refused(json!({"method":"POST","route":format!("{route}?force=1"),"body":body}));
        let mut extra = body.clone();
        extra["force"] = json!(true);
        refused(json!({"method":"POST","route":route,"body":extra}));
    }
    let [plan, apply, verify, probe] = setup_posts();
    for ((route, body), pointer, value) in [
        (&plan, "/role", json!("admin")),
        (&plan, "/schema_version", json!(2)),
        (&plan, "/runners/0/models", json!("model-a")),
        (&plan, "/projects/0", json!({"path":"C:/work"})),
        (&plan, "/incoming/allow", json!("yes")),
        (&plan, "/incoming/senders", json!(["a\nb"])),
        (&apply, "/plan_hash", json!("hash-1")),
        (&apply, "/client_request_id", json!("a b")),
        (&apply, "/desired/role", json!(null)),
        (&verify, "/dry_run", json!(false)),
        (&verify, "/task_kind", json!("implementation")),
        (&verify, "/permission_mode", json!("full_access")),
        (&probe, "/provider_id", json!("")),
    ] {
        let mut bad = body.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        refused(json!({"method":"POST","route":route,"body":bad}));
    }
}

fn setup_reply(status: &str, body: &str) -> Result<Value, DaemonClientError> {
    let (port, handle) = serve_once(ok_reply(body).replacen("200 OK", status, 1).leak());
    let (route, payload) = setup_posts()[1].clone();
    let reply = daemon_request(&api(port), request(json!({"method":"POST","route":route,"body":payload})));
    handle.join().unwrap();
    reply
}

#[test]
fn a_setup_refusal_keeps_its_stage_and_only_checked_fields() {
    let reply = setup_reply("503 Service Unavailable", r#"{"error":{"code":"settings_unavailable","message":"C:/secret"},
        "stage":"projects","path":"C:/secret","blockers":["project_changed",{"code":"root_missing","subject":"app","path":"C:/secret"},
        {"code":"Not A Code"},{"code":"x","subject":"a\nb"},7]}"#).unwrap();
    assert_eq!(reply, json!({"onboarding_refusal":{"status":503,"body":{"error":{"code":"settings_unavailable"},
        "stage":"projects","blockers":["project_changed",{"code":"root_missing","subject":"app"},{"code":"x"}]}}}));
    // An older daemon has no such route.
    let reply = setup_reply("404 Not Found", r#"{"error":{"code":"not_found"}}"#).unwrap();
    assert_eq!(reply["onboarding_refusal"], json!({"status":404,"body":{"error":{"code":"not_found"}}}));
    assert_eq!(setup_reply("500 Internal Server Error", "<html>").unwrap()["onboarding_refusal"], json!({"status":500,"body":{}}));
    assert_eq!(setup_reply("401 Unauthorized", "{}").unwrap_err().code, DaemonErrorCode::Unauthorized);
    assert_eq!(setup_reply("200 OK", "{}").unwrap_err().code, DaemonErrorCode::SchemaMismatch);
    assert_eq!(setup_reply("200 OK", "[]").unwrap_err().code, DaemonErrorCode::MalformedResponse);
}
