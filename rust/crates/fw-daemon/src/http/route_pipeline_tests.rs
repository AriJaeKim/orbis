#[test]
fn route_pipeline_host_memory_overrides_snapshot() {
    let mut status = dispatch_status(10.0, 10.0, 10.0);
    status["host"] = json!({"memory":{"used_percent":35.0}});
    let snap = Snapshot {
        status: &status.clone().into(),
        providers: &json!({}),
    };
    let raw = post(
        "/v1/dispatch/evaluate",
        &auth(&format!("Bearer {TOKEN}")),
        br#"{"task_kind":"implementation","risk_level":"medium"}"#,
    );
    let dir = crate::storage::tests::TempDir::new("route-memory");
    let evaluate = |host_memory| {
        let r = route_full(
            &raw,
            &snap,
            RouteServices {
                host_memory,
                toggles: Some(&ToggleStore::new(dir.path())),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        );
        assert_eq!(r.status, 200);
        body(&r)["considered_providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["reason"] == "host_ram_critical")
    };
    assert!(!evaluate(None));
    assert!(evaluate(crate::host::snapshot_from_bytes(1000, 60)));
}

#[test]
fn route_pipeline_peers_behind_serve_keep_distinct_sessions_and_overrides() {
    struct Nodes;
    impl crate::live_routes::FleetPeersBackend for Nodes {
        fn list_peers(&self) -> Vec<crate::live_routes::FleetPeer> {
            crate::live_routes::parse_tailscale_status_json(
                br#"{"Peer":{
                "a":{"HostName":"alpha","Online":true,"TailscaleIPs":["100.64.0.1"]},
                "b":{"HostName":"beta","Online":true,"TailscaleIPs":["100.64.0.2"]}
            }}"#,
            )
        }
    }
    let live = crate::live_routes::LiveServices::default().with_fleet_peers(Arc::new(Nodes));
    let (root, svc, _) = session_harness();
    crate::auth_store::init(&root, "owner", "test").unwrap();
    let policy = RagPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    let snap = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &snap,
            RouteServices {
                sessions: Some(&svc),
                live_services: Some(&live),
                workload_balancer: Some(&balancer),
                rag_policy: Some(&policy),
                toggles: Some(&toggles),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        )
    };
    let proxy = |ip: &str| {
        format!(
            "X-Forwarded-Proto: https\r\nX-Forwarded-For: {ip}\r\nTailscale-User-Login: same@example.org\r\n"
        )
    };
    let login = |ip| {
        send(&post(
            AUTH_LOGIN,
            &proxy(ip),
            br#"{"username":"owner","password":"test","scope":"peer"}"#,
        ))
    };
    let session = |ip| {
        let r = login(ip);
        assert_eq!(r.status, 200);
        auth(&format!(
            "Peer {}",
            body(&r)["peer_session"].as_str().unwrap()
        ))
    };
    let (a, b) = ("100.64.0.1", "100.64.0.2");
    let (first, second) = (session(a), session(b));
    let fleet = |ip, id: &str| send(&get(crate::live_routes::fleet_threads::LOCAL_PATH, &(proxy(ip) + id))).status;
    let inspect = |ip, session: &str| send(&post("/v1/peers?scope=thread_inspect",
        &(proxy(ip) + session), br#"{"source":"daemon","thread_id":"remote-chat"}"#));
    assert_eq!(inspect(a, &first).status, 403);
    assert_eq!(fleet(a, &first), 403); // A login alone is not a reciprocal link.
    balancer.simulated_named_link("alpha", a);
    balancer.simulated_named_link("beta", b);
    assert_eq!(fleet(a, &first), 200);
    assert_eq!(fleet(b, &first), 401);
    assert_eq!(inspect(b, &first).status, 401);
    assert_eq!(send(&post("/v1/peers?scope=thread_proxy", &(proxy(a) + &first), b"{}")).status, 403);
    assert_eq!(send(&post("/v1/peers?scope=thread_send", &auth(&format!("Bearer {TOKEN}")), b"{}")).status, 403);
    let store = svc.thread_store();
    store.lock().unwrap().create_thread(crate::threads::NewThread {
        id: Some("remote-chat".into()), title: "Remote".into(), provider: "codex".into(),
        model: "gpt-5".into(), project_id: None,
    }, Utc::now()).unwrap();
    store.lock().unwrap().append_message("remote-chat", crate::threads::NewMessage {
        id: Some("question".into()), role: "user".into(), content: "hello".into(),
        finish_reason: None, partial: false,
    }, Utc::now()).unwrap();
    let detail = inspect(a, &first);
    assert_eq!(detail.status, 200);
    assert_eq!(body(&detail)["messages"], json!([{"role":"user","content":"hello","truncated":false}]));
    let attempt = br#"{"source":"t3","thread_id":"remote-chat","message":"go","client_request_id":"reply1"}"#;
    assert_eq!(send(&post("/v1/peers?scope=thread_inspect", &(proxy(a) + &first), attempt)).status, 400);
    assert_eq!(send(&post("/v1/peers?scope=thread_send", &(proxy(a) + &first), attempt)).status, 503);
    assert_eq!(svc.get_thread("remote-chat").unwrap().messages.len(), 1);
    assert_eq!(send(&get("/v1/fleet/threads", &(proxy(a) + &first))).status, 401);
    let read = |ip, id: &str| send(&get("/v1/peers?scope=local", &(proxy(ip) + id))).status;
    assert_eq!(read(a, &first), 200);
    assert_eq!(read(b, &second), 200);
    assert_eq!(read(b, &first), 401);
    for invalid in [
        "100.64.0.3",
        "127.0.0.1",
        "100.64.0.1, 100.64.0.2",
        "100.64.0.1\r\nX-Forwarded-For: 100.64.0.2",
    ] {
        assert_eq!(login(invalid).status, 403);
        assert_eq!(read(invalid, &first), 403);
    }
    assert_eq!(
        send(&json_request(
            "PATCH",
            "/v1/toggles",
            &auth(&format!("Bearer {TOKEN}")),
            br#"{"fleet_sharing":{"services":true,"peers":{"beta":{"services":false}}}}"#
        ))
        .status,
        200
    );
    assert_eq!(read(a, &first), 200);
    assert_eq!(read(b, &second), 403);
    assert_eq!(fleet(b, &second), 403);
    assert_eq!(inspect(b, &second).status, 403);
    assert_eq!(send(&json_request("PATCH", "/v1/toggles", &auth(&format!("Bearer {TOKEN}")),
        br#"{"peer_verify_mode":"require"}"#)).status, 200);
    for denied in [inspect(a, &first),
        send(&post("/v1/peers?scope=thread_send", &(proxy(a) + &first), attempt))] {
        assert_eq!(denied.status, 403);
        assert_eq!(code(&denied), "peer_signature_missing");
    }
}

#[test]
fn route_pipeline_peers_and_balance_use_configured_services() {
    let (root, svc, _) = session_harness();
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    let telemetry =
        crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(24.0, 8.0);
    let snap = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let token = bearer();
    let request = |path: &str, configured: bool| {
        let raw = get(path, &auth(&format!("Bearer {TOKEN}")));
        route_full(
            &raw,
            &snap,
            RouteServices {
                sessions: Some(&svc),
                workload_balancer: configured.then_some(&balancer),
                resource_telemetry: Some(&telemetry),
                ..Default::default()
            },
            Some(&token),
            &T3QuotaConfig::default(),
            Utc::now(),
        )
    };
    for path in ["/v1/peers", "/v1/delegation/balance"] {
        let missing = request(path, false);
        assert_eq!(missing.status, 503);
        assert!(String::from_utf8_lossy(&missing.body).contains("balance_unavailable"));
        let response = request(path, true);
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        if path == "/v1/peers" {
            assert_eq!(body["peers"], json!([]));
        } else {
            assert_eq!(body["nodes"][0]["ram_pct"], 24.0);
        }
    }
}

#[test]
fn route_pipeline_peers_enforce_policy_on_authenticated_source() {
    let (root, svc, _) = session_harness();
    crate::auth_store::init(&root, "owner", "test").unwrap();
    let policy = RagPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    let snap = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let token = bearer();
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &snap,
            RouteServices {
                sessions: Some(&svc),
                workload_balancer: Some(&balancer),
                rag_policy: Some(&policy),
                toggles: Some(&toggles),
                ..Default::default()
            },
            Some(&token),
            &T3QuotaConfig::default(),
            Utc::now(),
        )
    };
    let login = send(&post(
        "/v1/auth/login",
        "",
        br#"{"username":"owner","password":"test","scope":"peer"}"#,
    ));
    assert_eq!(login.status, 200);
    let body: Value = serde_json::from_slice(&login.body).unwrap();
    let peer = auth(&format!("Peer {}", body["peer_session"].as_str().unwrap()));
    let raw = get("/v1/peers?scope=local", &peer);
    assert_eq!(send(&raw).status, 200);
    let patch = br#"{"fleet_sharing":{"services":true,"peers":{"localhost":{"services":false}}}}"#;
    assert_eq!(
        send(&json_request(
            "PATCH",
            "/v1/toggles",
            &auth(&format!("Bearer {TOKEN}")),
            patch
        ))
        .status,
        200
    );
    assert_eq!(send(&raw).status, 403);
}

fn trigger_next_auto_clear(svc: &SessionService, id: &str) {
    svc.set_context_policy(crate::context_policy::ContextPolicy {
        auto_compact_enabled: false,
        auto_clear_enabled: true,
        auto_clear_threshold_tokens: Some(5000),
        ..Default::default()
    }).unwrap();
    let handle = svc.thread_store();
    let store = handle.lock().unwrap();
    for content in ["prior ".repeat(4200), "Private checkpoint".to_owned()] {
        store.append_message(id, crate::threads::NewMessage {
            id: None, role: "assistant".into(), content, partial: false, finish_reason: None,
        }, at(NOW)).unwrap();
    }
}

#[test]
fn route_pipeline_peers_list_answers_while_discovery_is_blocked() {
    use std::sync::{Mutex, mpsc};
    const LIMIT: Duration = Duration::from_secs(10);
    struct Blocked(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>);
    impl crate::live_routes::FleetPeersBackend for Blocked {
        fn list_peers(&self) -> Vec<crate::live_routes::FleetPeer> {
            let _ = self.0.send(());
            // Held until the test drops its sender.
            let _ = self.1.lock().unwrap().recv_timeout(LIMIT);
            Vec::new()
        }
    }
    let (entered, started) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (root, svc, _) = session_harness();
    let mut live = crate::live_routes::LiveServices::default()
        .with_fleet_peers(Arc::new(Blocked(entered, Mutex::new(gate))));
    live.daemon_dir = Some(root.clone());
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    let snap = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let begun = std::time::Instant::now();
    for _ in 0..20 {
        let response = route_full(
            &get("/v1/peers", &auth(&format!("Bearer {TOKEN}"))),
            &snap,
            RouteServices {
                sessions: Some(&svc),
                live_services: Some(&live),
                workload_balancer: Some(&balancer),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        );
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!((&body["peers"], &body["t3"]), (&json!([]), &Value::Null));
    }
    // Discovery did start, on another thread, and is still blocked.
    started.recv_timeout(LIMIT).unwrap();
    assert!(started.try_recv().is_err(), "polls must share one refresh");
    assert!(begun.elapsed() < LIMIT);
    drop(release);
}

#[test]
fn project_pool_routes_report_budgets_and_hold_paused_projects() {
    let (root, svc, _) = session_harness();
    let toggles = ToggleStore::new(&root);
    let policy = AutoPolicyStore::new(&root);
    let telemetry =
        crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(24.0, 8.0);
    let live = delegate_guards::healthy();
    let pools = json!([{"project_id":"orbis","enabled":false}, {"project_id":"elnath"},
        {"project_id":"remote","preferred_hosts":["linked.example.org"]}]);
    let patch = json!({"engine_settings":{
        "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"",
        "phone_https_bridge":false, "parallel_streams":null,
        "slot_refill":{"enabled":false, "min_active_streams":1, "max_active_streams":4, "project_pools":pools},
        "limits":{"max_concurrent_agents":null, "max_open_prs":null, "max_backlog_items":null}
    }});
    toggles.apply_patch(&serde_json::from_value(patch).unwrap(), 1).unwrap();
    let send = |raw: &[u8]| {
        let response = route_full(
            raw,
            &Snapshot { status: &live_delegate_status().into(), providers: &providers() },
            RouteServices {
                sessions: Some(&svc),
                toggles: Some(&toggles),
                auto_policy: Some(&policy),
                live_services: Some(&live),
                resource_telemetry: Some(&telemetry),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        );
        (response.status, serde_json::from_slice::<Value>(&response.body).unwrap())
    };
    const PATH: &str = "/v1/slot-refill/pools";
    let header = auth(&format!("Bearer {TOKEN}"));
    assert_eq!(send(&get(PATH, "")).0, 401);
    assert_eq!(send(&post(PATH, &header, b"{}")).0, 405);
    let (status, body) = send(&get(PATH, &header));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["projects"].as_array().unwrap().len(), 3);
    assert_eq!(body["hosts"][0]["host_id"], "local");

    let evaluate = |project: Value| {
        let input = json!({"task_kind":"review","risk_level":"low","prompt":"Adjust the palette","project_id":project});
        send(&post("/v1/dispatch/evaluate", &header, input.to_string().as_bytes()))
    };
    let (_, open) = evaluate(json!("elnath"));
    assert_eq!(open["action"], "delegate", "{open}");
    assert_eq!(open["project_budget"]["new_starts"], 1);
    let (_, paused) = evaluate(json!("orbis"));
    assert_eq!((&paused["action"], &paused["reason"]), (&json!("hold"), &json!("project_budget")));
    assert_eq!(evaluate(json!("remote")).1["reason"], "project_budget");
    assert_eq!(evaluate(json!(" ")).0, 400);
    assert!(evaluate(Value::Null).1.get("project_budget").is_none());
}
