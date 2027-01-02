fn live_delegate_status() -> Value {
    let mut status = dispatch_status(30., 30., 30.);
    let now = json!(Utc::now());
    status["snapshot_at"] = now.clone();
    for meter in status["meters"].as_object_mut().unwrap().values_mut() {
        meter["as_of"] = now.clone();
    }
    status
}

fn balance_request(server: &LoopbackServer, svc: &Arc<SessionService>, raw: &[u8]) -> (u16, Value) {
    let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket.write_all(raw).unwrap();
    let snap = Snapshot {
        status: &live_delegate_status().into(),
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
        Some(Arc::new(crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(70.0, 70.0)));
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
fn auto_delegate_scales_effective_heavy_jobs_with_host_headroom() {
    let (root, svc, _stub) = session_harness();
    let svc = Arc::new(svc);
    let mut server = LoopbackServer::bind(0, Some(bearer())).unwrap().with_workload_balancer(root.clone());
    // Low load (32% RAM, 17% CPU vs 85%/85%): base 1 scales up to the two-build cap.
    server.resource_telemetry = Some(Arc::new(crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(32.0, 17.0)));
    let (header, send) = (auth(&format!("Bearer {TOKEN}")), |raw: &[u8]| balance_request(&server, &svc, raw));
    let mut policy = serde_json::to_value(crate::workload_balancer::BalancePolicy::default()).unwrap();
    (policy["max_heavy_jobs"], policy["local_capabilities"]) = (json!(1), json!(["provider:codex"]));
    let put = json_request("PUT", "/v1/delegation/balance/policy", &header, policy.to_string().as_bytes());
    assert_eq!(send(&put).0, 200);
    let bal = send(&get("/v1/delegation/balance", &header));
    assert_eq!((bal.0, &bal.1["policy"]["max_heavy_jobs"], &bal.1["effective_max_heavy_jobs"]), (200, &json!(1), &json!(2)));
    assert_eq!((&bal.1["resource_headroom_slots"], &bal.1["nodes"][0]["effective_max_heavy_jobs"]), (&json!(1), &json!(2)));
    assert_eq!(send(&post("/v1/threads", &header, br#"{"id":"thr_scale","title":"Scale","provider":"codex","model":"gpt-6.2-sol"}"#)).0, 201);
    let run = |id| {
        let body = json!({"id": id, "parent_thread_id": "thr_scale", "provider": "codex",
            "model": "gpt-6.2-sol", "prompt": "Run tests", "target_node": "auto"}).to_string();
        send(&post("/v1/delegates", &header, body.as_bytes()))
    };
    for id in ["del_s1", "del_s2"] { assert_eq!(run(id).0, 201, "admit {id}"); }
    let saturated = run("del_s4");
    assert_eq!((saturated.0, &saturated.1["error"]["code"]), (503, &json!("delegation_saturated")));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn peer_link_changes_use_bounded_workers() {
    let (root, svc, _) = session_harness();
    let svc = Arc::new(svc);
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root);
    let header = auth(&format!("Bearer {TOKEN}"));
    let unlink = post(
        "/v1/peers",
        &header,
        br#"{"action":"unlink","node_id":"missing"}"#,
    );
    let link = post(
        "/v1/peers",
        &header,
        br#"{"action":"link","url":"invalid","username":"user","password":"test"}"#,
    );
    server.active_peer_dispatches.store(2, Ordering::SeqCst);
    for raw in [&link, &unlink] {
        assert_eq!(balance_request(&server, &svc, raw).0, 429);
    }
    server.active_peer_dispatches.store(0, Ordering::SeqCst);
    assert_eq!(balance_request(&server, &svc, &unlink).0, 404);
    assert_eq!(balance_request(&server, &svc, &link).0, 400);
}

#[test]
fn peer_link_requires_explicit_read_only_and_matches_agy_catalog() {
    let (root, svc, stub) = session_harness();
    let svc = Arc::new(svc);
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root);
    server.workload_balancer.as_ref().unwrap().simulated_link();
    // A selected linked peer hits the worker cap before any network operation.
    server.active_peer_dispatches.store(2, Ordering::SeqCst);
    let header = auth(&format!("Bearer {TOKEN}"));
    let send = |input: &Value| {
        balance_request(
            &server,
            &svc,
            &post("/v1/delegates", &header, input.to_string().as_bytes()),
        )
    };
    let mut input = json!({"parent_thread_id":"main-console","provider":"gemini",
        "model":"gemini-4-neon","target_node":"auto","prompt":"Summarize","task_kind":"research"});
    assert_eq!(send(&input).1["error"]["code"], "delegation_saturated");
    input["permission_mode"] = json!("supervised");
    assert_eq!(send(&input).1["error"]["code"], "delegation_saturated");
    input["permission_mode"] = json!("read_only");
    for alias in ["gemini", "antigravity", "agy"] {
        input["provider"] = json!(alias);
        input["required_capabilities"] = json!([format!("provider:{alias}")]);
        let result = send(&input);
        assert_eq!(result.0, 429, "{result:?}");
    }
    let parent = br#"{"id":"project_parent","title":"Project","provider":"codex","model":"gpt-6.2-sol","project_id":"demo"}"#;
    assert_eq!(
        balance_request(&server, &svc, &post("/v1/threads", &header, parent)).0,
        201
    );
    input["parent_thread_id"] = json!("project_parent");
    assert_eq!(send(&input).1["error"]["code"], "delegation_saturated");
    input["parent_thread_id"] = json!("main-console");
    input["model"] = json!("unadvertised");
    assert_eq!(send(&input).1["error"]["code"], "delegation_saturated");
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn peer_handoff_pins_the_exact_link_and_never_falls_back_to_local() {
    let (root, svc, stub) = session_harness();
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    balancer.simulated_link();
    let mut body = json!({
        "id":"handoff_id","provider":"codex","model":"gpt-6.2-sol",
        "parent_thread_id":"main-console","permission_mode":"read_only","task_kind":"research",
        "prompt":"Summarize", "target_node":"linked.example.org","remote_project_id":"shared"
    });
    let place = |input: &Value| {
        place_delegate(
            input.to_string().as_bytes(),
            &svc,
            &Snapshot {
                status: &dispatch_status(30., 30., 30.).into(),
                providers: &providers(),
            },
            None,
            None,
            BalanceContext {
                authenticated: true,
                balancer: Some(&balancer),
                ..Default::default()
            },
            at(NOW),
        )
    };
    for (key, value) in [
        ("remote_project_id", "other"),
        ("target_node", "unlinked.example.org"),
        ("target_node", "local"),
        ("target_node", "auto"),
        ("permission_mode", "supervised"),
    ] {
        let mut bad = body.clone();
        bad[key] = json!(value);
        assert!(place(&bad).is_err(), "{key}={value}");
    }
    body["prompt_context"] = json!("private context");
    let DelegatePlacement::Remote {
        endpoint, input, ..
    } = place(&body).unwrap()
    else {
        panic!()
    };
    assert_eq!(endpoint.name, "linked.example.org");
    assert_eq!(input.remote_project_id.as_deref(), Some("shared"));
    assert_eq!(input.target_node.as_deref(), Some("local"));
    assert!(input.prompt_context.is_none());
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn delegate_placement_fails_over_and_replays_the_selected_route() {
    for target in [Some("local"), None] {
        assert_ranked_replay(target, true, true);
    }
}

#[test]
fn delegate_placement_default_balancer_allows_implicit_auto() {
    for sampled in [true, false] {
        assert_ranked_replay(None, false, sampled);
    }
}

fn assert_ranked_replay(target: Option<&str>, configured: bool, sampled: bool) {
    let (root, svc, stub) = session_harness();
    let policy = AutoPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    if configured {
        let patch = serde_json::from_value(json!({"local_capabilities":["provider:claude"]})).unwrap();
        balancer.patch_policy(patch).unwrap();
    }
    let fleet = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::FullFleet,
        ..Default::default()
    };
    std::fs::write(policy.policy_path(), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let live = delegate_guards::healthy();
    let telemetry = crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(32., 17.);
    let mut input = json!({"id":"ranked","client_request_id":"ranked","parent_thread_id":"main-console",
        "provider":"auto","permission_mode":"read_only","task_kind":"research",
        "prompt":"Summarize this text"});
    if let Some(node) = target {
        input["target_node"] = json!(node);
    }
    let send = |input: &serde_json::Value| {
        let result = place_delegate(input.to_string().as_bytes(), &svc,
            &Snapshot { status: &dispatch_status(45., 20., 60.).into(), providers: &json!({}) },
            Some(&toggles), Some(&policy), BalanceContext {
                authenticated: true, balancer: Some(&balancer), live: Some(&live),
                telemetry: sampled.then_some(&telemetry), ..Default::default()
            }, at(NOW)).unwrap_or_else(|err| panic!("{}", body(&err)));
        let DelegatePlacement::Local(response) = result else { panic!() };
        (response.status, body(&response))
    };
    let route = send(&input).1["routing"].clone();
    if !configured {
        assert_eq!(route["provider"], "codex");
        assert_eq!(stub.recorded_runs().len(), 1);
        return;
    }
    assert_eq!(route["provider"], "claude");
    assert_eq!(route["reason"], "prelaunch_failover");
    assert_eq!(route["fallbacks_attempted"][0], "codex");
    assert_eq!(send(&input).1["routing"], route);

    // Keep the receipt without projecting a local run.
    use crate::execution_journal::{Admission, Ticket};
    input["id"] = json!("missing");
    input["client_request_id"] = json!("missing");
    let request: CreateDelegateBody = serde_json::from_value(input.clone()).unwrap();
    let dir = svc.thread_store().lock().unwrap().state_dir().to_owned();
    let Admission::New(ticket) = Ticket::begin_submitted(
        &dir, "delegate/main-console", "missing", &request, "missing", None,
    ).unwrap() else { panic!() };
    ticket.confirm_routed(202, Some(serde_json::from_value(route.clone()).unwrap())).unwrap();
    let (status, replay) = send(&input);
    assert_eq!(status, 202);
    assert_eq!(replay["routing"], route);
    assert_eq!(stub.recorded_runs().len(), 1);
}

fn local_codex_capacity(
    balancer: &crate::workload_balancer::WorkloadBalancer,
) -> crate::resource_telemetry::ResourceTelemetry {
    balancer.patch_policy(crate::workload_balancer::BalancePolicyPatch {
        local_capabilities: Some(vec!["provider:codex".into()]),
        ..Default::default()
    }).unwrap();
    crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(32., 17.)
}

#[test]
fn peer_auto_provider_uses_implicit_link_only_with_mesh_preference() {
    let (root, svc, stub) = session_harness();
    let policy = AutoPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    balancer.simulated_link();
    let telemetry = local_codex_capacity(&balancer);
    let mut fleet = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::FullFleet,
        ..Default::default()
    };
    fleet.peer_roles.insert(
        "linked.example.org".into(),
        crate::auto_policy::PeerRole::FullWorker,
    );
    std::fs::write(policy.policy_path(), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let live = delegate_guards::healthy();
    for prefer in [false, true] {
        toggles
            .apply_patch(
                &crate::toggles::TogglePatch {
                    prefer_local_colab_mesh_delegates: Some(prefer),
                    ..Default::default()
                },
                at(NOW).timestamp_millis(),
            )
            .unwrap();
        for explicit in [false, true] {
            let id = format!("opt_{prefer}_{explicit}");
            let input = json!({"id":id, "parent_thread_id":"main-console","provider":"auto",
                "permission_mode":"read_only","task_kind":"research","prompt":"Summarize this text",
                "target_node":explicit.then_some("auto")});
            let place = || place_delegate(
                input.to_string().as_bytes(),
                &svc,
                &Snapshot {
                    status: &dispatch_status(45., 20., 60.).into(),
                    providers: &json!({}),
                },
                Some(&toggles),
                Some(&policy),
                BalanceContext {
                    authenticated: true,
                    balancer: Some(&balancer),
                    live: Some(&live),
                    telemetry: Some(&telemetry),
                    ..Default::default()
                },
                at(NOW),
            )
            .unwrap_or_else(|err| panic!("{id}: {}", body(&err)));
            match place() {
                DelegatePlacement::Local(response) => {
                    assert!(!prefer && !explicit, "{id}: {}", body(&response));
                    stub.finish_success(&id, "done").unwrap();
                }
                DelegatePlacement::Remote { input, endpoint, mut pending, .. } => {
                    assert!(prefer || explicit, "{id}");
                    assert_eq!(input.provider, "codex");
                    assert!(input.effort.is_some());
                    let wire = serde_json::to_vec(&input).unwrap();
                    let received: CreateDelegateBody = serde_json::from_slice(&wire).unwrap();
                    assert_eq!(received.effort, input.effort);
                    assert_eq!(received.task_kind, input.task_kind);
                    assert_eq!(received.model, input.model);
                    assert!(received.routing.is_none());
                    let response = crate::workload_balancer::routed_response(
                        json_response(201, &json!({"delegate":{"id":id}})), input.routing.clone());
                    let route = body(&response)["routing"].clone();
                    assert_eq!(route["mode"], "auto");
                    assert_eq!(route["effort"], json!(input.effort));
                    assert_ne!(route["target_node"], "local");
                    let ticket = pending.start().unwrap();
                    ticket.bind_peer(&endpoint.name, endpoint.config.port, input.routing.clone()).unwrap();
                    ticket.resolve_peer(201).unwrap();
                    let DelegatePlacement::Remote { input, pending, .. } = place() else { panic!() };
                    assert!(pending.lookup.is_some());
                    assert_eq!(json!(input.routing), route);
                }
            }
        }
    }
}

#[test]
fn failover_http_lease_requires_peer_scope_and_rejects_replay() {
    let (root, svc, _) = session_harness();
    let svc = Arc::new(svc);
    crate::auth_store::init(&root, "owner", "test").unwrap();
    let (a, b) = crate::failover_leases::tests::pair();
    b.simulated_refused_link();
    let mut server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    server.workload_balancer = Some(b);
    server.web_host.core_dir = Some(root.clone());
    server.toggles = Some(ToggleStore::new(&root));
    let send = |raw: &[u8]| balance_request(&server, &svc, raw);
    let path = "/v1/peers?scope=lease";
    assert_eq!(send(&get(path, "")).0, 401);
    assert_eq!(send(&get(path, &auth(&format!("Bearer {TOKEN}")))).0, 403);
    let (status, result) = send(&post(
        "/v1/auth/login", "", br#"{"username":"owner","password":"test","scope":"peer"}"#,
    ));
    assert_eq!(status, 200);
    let peer = auth(&format!("Peer {}", result["peer_session"].as_str().unwrap()));
    let (status, view) = send(&get(path, &peer));
    assert_eq!(status, 200, "{view}");
    let mut lease = view["lease"].clone();
    assert_eq!(lease["epoch"], 1);
    let submit = |lease: &Value| send(&post("/v1/peers?scope=lease_handoff", &peer, lease.to_string().as_bytes()));
    assert_eq!(submit(&lease).0, 409);
    lease["epoch"] = json!(2);
    lease["draining"] = json!(true);
    lease["successor"] = view["node_id"].clone();
    assert_eq!(submit(&lease).0, 200);
    assert_eq!(submit(&lease).0, 409);
    assert_eq!(send(&get(path, &peer)).1["lease"], lease);
    assert!(a.reserve_launch("backlog", "after-drain", 0).is_err());
}

#[test]
fn peer_http_routes_accept_scoped_work_but_reject_relay_and_arbitrary_projects() {
    let (root, svc, stub) = session_harness();
    let svc = Arc::new(svc);
    crate::auth_store::init(&root, "owner", "test").unwrap();
    let mut server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root.clone());
    server.web_host.core_dir = Some(root.clone());
    server.toggles = Some(ToggleStore::new(&root));
    server.resource_telemetry =
        Some(Arc::new(crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(24.0, 8.0)));
    let send = |raw: &[u8]| balance_request(&server, &svc, raw);
    let header = auth(&format!("Bearer {TOKEN}"));
    assert_eq!(send(&get("/v1/peers", "")).0, 401);
    let login = || {
        let body = br#"{"username":"owner","password":"test","scope":"peer"}"#;
        let (status, result) = send(&post("/v1/auth/login", "", body));
        assert_eq!(status, 200, "{result}");
        auth(&format!("Peer {}", result["peer_session"].as_str().unwrap()))
    };
    let peer = login();
    assert_eq!(send(&get("/v1/peers", &peer)).0, 401);
    for scope in ["t3_resume", "t3_auto", "t3_mirror", "t3_drain", "t3_forget"] {
        let path = format!("/v1/peers?scope={scope}");
        assert_eq!(send(&post(&path, "", b"{}")).0, 401);
        assert_eq!(send(&post(&path, &peer, b"{}")).0, 403);
        assert_eq!(send(&post(&path, &header, b"{}")).0, 503);
    }
    assert_eq!(send(&post("/v1/peers?scope=t3_checkpoints", &header, b"{}")).0, 403);
    assert_eq!(send(&post("/v1/peers?scope=t3_checkpoints", &peer, b"{}")).0, 403);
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
    input["task_kind"] = json!("research");
    assert_eq!(submit(&input).0, 403);
    input["permission_mode"] = json!("supervised");
    assert_eq!(submit(&input).0, 403);
    input["permission_mode"] = json!("read_only");
    input["task_kind"] = json!("fix");
    assert_eq!(submit(&input).0, 403);
    input["task_kind"] = json!("research");
    let before = svc.list_threads().unwrap().len();
    crate::estop::engage(&root, None, Utc::now()).unwrap();
    let (status, res) = submit(&input);
    assert_eq!((status, res["error"]["code"].as_str(), svc.list_threads().unwrap().len()), (503, Some("estop_active"), before), "{res}");
    let endpoint = crate::workload_balancer::PeerEndpoint {
        name: "peer.example.org".into(), ip: "127.0.0.1".into(),
        config: crate::workload_balancer::PeerConfig { port: 8444 }, session: None,
    };
    let stopped = crate::tailnet_dispatch::dispatch_outcome(
        Some((status, serde_json::to_vec(&res).unwrap())), &endpoint, "del_peer",
        || panic!("the receiver confirmed that ESTOP prevented submission"),
    );
    assert!(matches!(stopped, crate::tailnet_dispatch::Attempt::RejectedUnavailable(_)));
    crate::estop::clear(&root).unwrap();
    input["output_schema"] = json!({"type": "object"});
    let (status, refused) = submit(&input);
    assert_eq!((status, &refused["error"]["code"]), (409, &json!("peer_output_schema_unsupported")));
    input["output_schema"] = Value::Null;
    let (status, result) = submit(&input);
    assert_eq!(status, 201, "{result}");
    assert_eq!(result["delegate"]["parent_thread_id"], "new_on_sender");
    assert!(svc.get_thread("new_on_sender").is_err());
    let local = br#"{"id":"private","parent_thread_id":"main-console","provider":"codex","model":"gpt-6.2-sol","prompt":"Local work"}"#;
    assert_eq!(send(&post("/v1/delegates", &header, local)).0, 201);
    let (status, report) = send(&get("/v1/peers?scope=local", &peer));
    assert_eq!(status, 200, "{report}");
    // Only the private write consumes a slot. del_peer is read-only.
    assert_eq!(report["capacity"]["active_heavy_jobs"], 1);
    assert_eq!(report["agents"].as_array().unwrap().len(), 1);
    assert_eq!(report["agents"][0]["id"], "del_peer");
    assert!(!report.to_string().contains("Summarize"));
    assert!(report.get("agents_unchanged").is_none());
    let full: crate::workload_balancer::linked::Report = serde_json::from_value(report).unwrap();
    let tag = full.agents_tag();
    let poll = |session: &str| send(&get("/v1/peers?scope=local", &format!("{session}If-None-Match: {tag}\r\n"))).1;
    let compact = poll(&peer);
    assert_eq!(compact["agents"], json!([]));
    assert_eq!(compact["agents_unchanged"], tag);
    assert_eq!(compact["capacity"]["active_heavy_jobs"], 1);
    let result_path = "/v1/peers?scope=result&id=del_peer";
    assert_eq!(send(&get(result_path, &header)).0, 403);
    assert_eq!(
        send(&get("/v1/peers?scope=result&id=private", &peer)).0,
        404
    );
    let other = login();
    assert_eq!(send(&get(result_path, &other)).0, 404);
    assert_eq!(
        send(&get("/v1/peers?scope=local", &other)).1["agents"],
        json!([])
    );
    assert!(poll(&other).get("agents_unchanged").is_none());
    stub.finish_success("del_peer", "Answer from worker").unwrap();
    assert_eq!(poll(&peer)["agents"][0]["state"], "completed");
    let (status, result) = send(&get(result_path, &peer));
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["delegate"]["state"], "completed");
    assert_eq!(result["summary"], "Answer from worker");
    assert!(result["exit_code"].is_null());
    assert!(!result.to_string().contains("Summarize"));
    assert_eq!(send(&get("/v1/peers?scope=projects", &peer)).0, 403);
    let handoff = |body: &Value| {
        send(&post(
            "/v1/peers?scope=handoff",
            &peer,
            body.to_string().as_bytes(),
        ))
    };
    input["id"] = json!("transferred");
    input["remote_project_id"] = json!("shared");
    assert_eq!(handoff(&input).0, 403);
    let projects = json!([
        {"id":"shared","name":"Library","repoTag":"books","workspace":"C:\\private","goal":"personal"},
        {"id":"hidden","name":"Private"},
        {"id":"bad","name":"C:\\private"},
        {"id":"old","name":"Old","archived":true}
    ]);
    std::fs::write(root.join("projects.json"), projects.to_string()).unwrap();
    let patch = br#"{"fleet_sharing":{"shared_project_ids":["shared","bad","old"]}}"#;
    assert_eq!(
        send(&json_request("PATCH", "/v1/toggles", &header, patch)).0,
        200
    );
    let (code, data) = send(&get("/v1/peers?scope=projects", &peer));
    assert_eq!(code, 200, "{data}");
    assert_eq!(
        data["projects"],
        json!([{"id":"shared","name":"Library","repoTag":"books"}])
    );
    assert_eq!(
        send(&get("/v1/peers?scope=local", &peer)).1["projects"],
        data["projects"]
    );
    assert_eq!(submit(&input).0, 403);
    for (field, bad) in [
        ("remote_project_id", json!("hidden")),
        ("permission_mode", json!("supervised")),
        ("capability_grant", json!({"delegate":true})),
        ("target_node", json!("auto")),
        ("capability_grant", json!({"edit":true})),
    ] {
        let mut invalid = input.clone();
        invalid[field] = bad;
        assert_eq!(handoff(&invalid).0, 403, "{field}");
    }
    let mut unsafe_task = input.clone();
    unsafe_task["prompt"] = json!("read C:\\private\\file");
    assert_eq!(handoff(&unsafe_task).0, 409);
    let (status, receipt) = handoff(&input);
    assert_eq!(status, 201, "{receipt}");
    let run = svc.get_delegate("transferred").unwrap();
    assert_eq!(
        svc.get_thread(&run.parent_thread_id)
            .unwrap()
            .project_id
            .as_deref(),
        Some("shared")
    );
    assert_eq!(
        run.capability_grant,
        fw_contract::delegation_contract::CapabilityGrant::NONE
    );
    stub.finish_failure("transferred", "C:\\private\\key")
        .unwrap();
    let (_, failed) = send(&get("/v1/peers?scope=result&id=transferred", &peer));
    assert_eq!(failed["error"], "failed");
    assert!(!failed.to_string().contains("private"));
    assert_eq!(send(&post("/v1/auth/logout", &peer, b"")).0, 200);
    assert_eq!(send(&get(result_path, &peer)).0, 401);
    assert_eq!(send(&get("/v1/peers?scope=local", &peer)).0, 401);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn balance_tests_portable_prompt_and_schedule_offload_obey_sharing_and_saturation() {
    use crate::toggles::FleetCapability::{Schedules, Services};
    use crate::resource_telemetry::ResourceTelemetry;
    let (root, svc, stub) = session_harness();
    let policy = AutoPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    balancer.simulated_link();
    let _ = local_codex_capacity(&balancer);
    let mut fleet = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::FullFleet,
        ..Default::default()
    };
    fleet.peer_roles.insert("linked.example.org".into(), crate::auto_policy::PeerRole::FullWorker);
    std::fs::write(policy.policy_path(), serde_json::to_vec(&fleet).unwrap()).unwrap();
    for (cap, ram, cpu, allowed) in [
        (Services, 85., 10., true), (Schedules, 20., 85., true),
        (Schedules, 85., 10., false), (Services, 15., 10., true),
    ] {
        let patch = json!({
            "prefer_local_colab_mesh_delegates":ram < 20.,
            "fleet_sharing":{"peers":{"linked.example.org":{"schedules":allowed}}}
        });
        toggles.apply_patch(&serde_json::from_value(patch).unwrap(), at(NOW).timestamp_millis()).unwrap();
        let input = json!({
            "id":"portable", "parent_thread_id":"main-console","provider":"auto",
            "permission_mode":"read_only","task_kind":"research","target_node":"auto",
            "prompt":"Summarize this text", "text_only":false
        });
        let live = delegate_guards::sample(Some(ram), Some(200.), Some(0));
        let telemetry = ResourceTelemetry::with_host_sample_for_test(ram, cpu);
        let result = place_delegate(input.to_string().as_bytes(), &svc,
            &Snapshot { status: &dispatch_status(45.,20.,60.).into(), providers: &json!({}) },
            Some(&toggles), Some(&policy), BalanceContext {
                authenticated:true, balancer:Some(&balancer), portable:Some(cap),
                live:Some(&live), telemetry:Some(&telemetry), ..Default::default()
            }, at(NOW));
        match result {
            Ok(DelegatePlacement::Remote {endpoint, input, pending, ..}) => {
                assert!(allowed);
                assert_eq!(endpoint.name,"linked.example.org");
                assert!(peers::portable_request(&input));
                if ram >= 85. || cpu >= 85. {
                    assert!(pending.local.is_none());
                }
            }
            Err(r) if !allowed => assert_eq!(r.status,503),
            Err(r) => panic!("unexpected denial: {}",body(&r)),
            _ => panic!("unexpected local execution"),
        }
    }
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn balance_tests_prompt_auto_uses_link_then_local_only_with_capacity() {
    let (root, svc, stub) = session_harness();
    let policy = AutoPolicyStore::new(&root);
    let toggles = ToggleStore::new(&root);
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
    let healthy = local_codex_capacity(&balancer);
    balancer.simulated_refused_link();
    let mut fleet = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::FullFleet,
        ..Default::default()
    };
    fleet.peer_roles.insert("linked.example.org".into(), crate::auto_policy::PeerRole::FullWorker);
    std::fs::write(policy.policy_path(), serde_json::to_vec(&fleet).unwrap()).unwrap();
    let patch = json!({"prefer_local_colab_mesh_delegates":true,
        "auto_delegation":{"enabled":true,"mode":"smart","always_delegate":false}});
    toggles.apply_patch(&serde_json::from_value(patch).unwrap(), at(NOW).timestamp_millis()).unwrap();
    let mut web = WebHostConfig::new().with_prompt_executor(Arc::new(
        crate::web_host_routes::tests::StubPromptExecutor::new("inline"),
    ));
    web.task_routing_toggles = Some(toggles.clone());
    let key = crate::threads::ThreadKey::parse("main-console").unwrap();
    let save: crate::threads::bookmark::ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"Private bookmark"})).unwrap();
    let handle = svc.thread_store();
    handle.lock().unwrap().save_bookmark(&key, save.into(), at(NOW)).unwrap();
    let request = |telemetry, read_only: bool| {
        let body = json!({"provider":"auto","target_node":"auto","read_only":read_only,
            "thread_id":"main-console","record_in_thread":true,"prompt":"Summarize the notes"});
        let mut status = live_delegate_status();
        status["meters"]["codex"]["five_hour"]["pct"] = json!(10.);
        status["meters"]["gemini"]["primary"]["pct"] = json!(65.);
        route_full(&post("/v1/prompt", &auth(&format!("Bearer {TOKEN}")), body.to_string().as_bytes()),
            &Snapshot {status:&status.clone().into(), providers:&json!({})},
            RouteServices {
                sessions:Some(&svc), web_host:Some(&web), toggles:Some(&toggles),
                auto_policy:Some(&policy), live_services:Some(&delegate_guards::healthy()),
                workload_balancer:Some(&balancer), resource_telemetry:Some(telemetry),
                ..Default::default()
            }, Some(&bearer()), &T3QuotaConfig::default(), Utc::now())
    };
    let full = crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(24.,85.);
    assert_eq!(code(&request(&full, false)), "portable_prompt_required");
    let denied = request(&full, true);
    assert_eq!(code(&denied), "peer_dispatch_unavailable", "{}", body(&denied));
    assert!(stub.recorded_runs().is_empty());
    assert!(handle.lock().unwrap().thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
    let accepted = request(&healthy, true);
    assert_eq!(accepted.status, 200, "{}", body(&accepted));
    assert_eq!(stub.recorded_runs().len(), 1);
}
