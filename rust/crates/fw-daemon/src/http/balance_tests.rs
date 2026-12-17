fn balance_request(server: &LoopbackServer, svc: &Arc<SessionService>, raw: &[u8]) -> (u16, Value) {
    let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket.write_all(raw).unwrap();
    let snap = Snapshot {
        status: &status(),
        providers: &providers(),
    };
    assert!(server.serve_one_with_sessions(&snap, Some(svc)).unwrap());
    let mut wire = String::new();
    socket.read_to_string(&mut wire).unwrap();
    let (headers, payload) = wire.split_once("\r\n\r\n").unwrap();
    (
        headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(payload).unwrap(),
    )
}

#[test]
fn delegation_balance_routes_require_auth_and_validate_atomic_policy_updates() {
    const PATH: &str = "/v1/delegation/balance";
    const POLICY: &str = "/v1/delegation/balance/policy";
    let (root, svc, _) = session_harness();
    let svc = Arc::new(svc);
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root.clone());
    let header = auth(&format!("Bearer {TOKEN}"));
    let send = |raw: &[u8]| balance_request(&server, &svc, raw);
    let put = |hdr, value: &Value| json_request("PUT", POLICY, hdr, value.to_string().as_bytes());
    assert_eq!(send(&get(PATH, "")).0, 401);
    let original = send(&get(PATH, &header));
    assert_eq!(original.0, 200);
    assert_eq!(original.1["nodes"][0]["load_status"], "unknown");
    assert_eq!(original.1["nodes"][0]["ram_pct"], Value::Null);
    assert_eq!(original.1["nodes"][0]["cpu_pct"], Value::Null);
    assert_eq!(original.1["decision"]["status"], "saturated");

    let mut policy = original.1["policy"].clone();
    policy["max_ram_pct"] = json!(72.0);
    policy["node_weights"]["workstation.example.ts.net"] = json!(2.0);
    policy["peers"]["workstation.example.ts.net"] = json!({"port": 8444});
    assert_eq!(send(&put("", &policy)).0, 401);
    assert_eq!(send(&put(&header, &policy)).0, 200);
    let after = send(&get(PATH, &header));
    assert_eq!(after.1["policy"], policy);
    assert_eq!(after.1["nodes"][1]["load_status"], "unknown");
    assert_eq!(after.1["nodes"][1]["active_heavy_jobs"], Value::Null);
    for (key, value) in [
        ("max_cpu_pct", json!(101)),
        ("max_heavy_jobs", json!(0)),
        ("anti_pin_spread_penalty", json!(-1)),
        ("node_weights", json!({"local": 0})),
        ("peers", json!({"localhost": {"port": 8444}})),
        ("unknown", json!(true)),
    ] {
        let mut invalid = policy.clone();
        invalid[key] = value;
        assert_eq!(send(&put(&header, &invalid)).0, 400, "{key}");
    }
    let restarted = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root.clone());
    assert_eq!(
        balance_request(&restarted, &svc, &get(PATH, &header)).1["policy"],
        policy
    );
    let no_token = LoopbackServer::bind(0, None)
        .unwrap()
        .with_workload_balancer(root.clone());
    assert_eq!(balance_request(&no_token, &svc, &get(PATH, &header)).0, 401);
    assert_eq!(
        balance_request(&no_token, &svc, &put(&header, &policy)).0,
        401
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_delegate_admits_local_work_and_stops_at_the_live_job_cap() {
    let (root, svc, stub) = session_harness();
    let svc = Arc::new(svc);
    let mut server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root.clone());
    server.resource_telemetry =
        Some(crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(32.0, 17.0));
    let header = auth(&format!("Bearer {TOKEN}"));
    let send = |raw: &[u8]| balance_request(&server, &svc, raw);
    let mut policy =
        serde_json::to_value(crate::workload_balancer::BalancePolicy::default()).unwrap();
    policy["max_heavy_jobs"] = json!(1);
    policy["local_capabilities"] = json!(["provider:codex"]);
    assert_eq!(
        send(&json_request(
            "PUT",
            "/v1/delegation/balance/policy",
            &header,
            policy.to_string().as_bytes()
        ))
        .0,
        200
    );
    assert_eq!(
        send(&post(
            "/v1/threads",
            &header,
            br#"{"id":"thr_balance","title":"Balance","provider":"codex","model":"gpt-6.2-sol"}"#
        ))
        .0,
        201
    );
    let run = |id| {
        let payload = json!({
            "id": id, "parent_thread_id": "thr_balance", "provider": "codex",
            "model": "gpt-6.2-sol", "prompt": "Run tests", "target_node": "auto",
        });
        send(&post(
            "/v1/delegates",
            &header,
            payload.to_string().as_bytes(),
        ))
    };
    let started = run("del_one");
    assert_eq!(started.0, 201, "{}", started.1);
    assert_eq!(started.1["target_node"], "local");
    let saturated = run("del_two");
    assert_eq!(saturated.0, 503);
    assert_eq!(saturated.1["error"]["code"], "delegation_saturated");
    assert!(svc.get_delegate("del_two").is_err());
    stub.finish_success("del_one", "done").unwrap();
    assert_eq!(run("del_two").0, 201);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn peer_http_routes_accept_scoped_work_but_reject_relay_and_arbitrary_projects() {
    let (root, svc, _) = session_harness();
    let svc = Arc::new(svc);
    crate::auth_store::init(&root, "owner", "test").unwrap();
    let mut server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root.clone());
    server.web_host.core_dir = Some(root.clone());
    server.toggles = Some(ToggleStore::new(&root));
    server.resource_telemetry =
        Some(crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(24.0, 8.0));
    let send = |raw: &[u8]| balance_request(&server, &svc, raw);
    let header = auth(&format!("Bearer {TOKEN}"));
    assert_eq!(send(&get("/v1/peers", "")).0, 401);
    let (status, result) = send(&post(
        "/v1/auth/login",
        "",
        br#"{"username":"owner","password":"test","scope":"peer"}"#,
    ));
    assert_eq!(status, 200, "{result}");
    let peer = auth(&format!(
        "Peer {}",
        result["peer_session"].as_str().unwrap()
    ));
    assert_eq!(send(&get("/v1/peers", &peer)).0, 401);
    let mut policy = crate::workload_balancer::BalancePolicy::default();
    policy.local_capabilities.push("provider:codex".into());
    assert_eq!(
        send(&json_request(
            "PUT",
            "/v1/delegation/balance/policy",
            &header,
            &serde_json::to_vec(&policy).unwrap()
        ))
        .0,
        200
    );
    let route = "/v1/peers?scope=delegate";
    let mut input = json!({"id":"del_peer","parent_thread_id":"new_on_sender","provider":"codex",
        "model":"gpt-6.2-sol","prompt":"Summarize this text","target_node":"auto"});
    let submit = |body: &Value| send(&post(route, &peer, body.to_string().as_bytes()));
    assert_eq!(submit(&input).0, 403);
    input["target_node"] = json!("local");
    input["repo_path"] = json!("disallowed");
    assert_eq!(submit(&input).0, 403);
    input["repo_path"] = Value::Null;
    let (status, result) = submit(&input);
    assert_eq!(status, 201, "{result}");
    assert_eq!(result["delegate"]["parent_thread_id"], "new_on_sender");
    assert!(svc.get_thread("new_on_sender").is_err());
    let (status, report) = send(&get("/v1/peers?scope=local", &peer));
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["capacity"]["active_heavy_jobs"], 1);
    assert_eq!(report["agents"][0]["id"], "del_peer");
    assert!(!report.to_string().contains("Summarize"));
    assert_eq!(send(&post("/v1/auth/logout", &peer, b"")).0, 200);
    assert_eq!(send(&get("/v1/peers?scope=local", &peer)).0, 401);
    let _ = std::fs::remove_dir_all(root);
}
