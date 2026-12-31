#[test]
fn a_linked_computer_leases_backlog_tasks_under_its_own_name() {
    let (root, svc, _) = session_harness();
    let svc = Arc::new(svc);
    crate::auth_store::init(&root, "owner", "test").unwrap();
    let balancer = Arc::new(crate::workload_balancer::WorkloadBalancer::new(root.clone()));
    let mut server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    server.workload_balancer = Some(balancer.clone());
    server.web_host.core_dir = Some(root.clone());
    let toggles = ToggleStore::new(&root);
    server.toggles = Some(toggles.clone());
    let set = |patch: Value| toggles.apply_patch(&serde_json::from_value(json!({"fleet_sharing": patch})).unwrap(), 1).unwrap();
    std::fs::write(root.join("projects.json"), json!([{"id": "shared", "name": "Library", "repoTag": "books"}]).to_string()).unwrap();
    set(json!({"backlog_main": "local", "shared_project_ids": ["shared"]}));
    let item = crate::backlog::Entry { repo: "books".into(), title: "task".into(), ..Default::default() };
    let id = crate::backlog::Ledger::open(&root).unwrap().upsert(&item).unwrap();
    let send = |raw: &[u8]| balance_request(&server, &svc, raw);
    let (_, login) = send(&post("/v1/auth/login", "", br#"{"username":"owner","password":"test","scope":"peer"}"#));
    let peer = auth(&format!("Peer {}", login["peer_session"].as_str().unwrap()));
    let path = "/v1/peers?scope=backlog_claim";
    let claim = json!({"op": "claim", "id": id, "request": {"host_id": "pretend", "worker_id": "w"}}).to_string();
    let ask = |auth: &str| send(&post(path, auth, claim.as_bytes()));
    assert_eq!(ask("").0, 401);
    assert_eq!(ask(&auth(&format!("Bearer {TOKEN}"))).0, 403);
    assert_eq!(ask(&peer).0, 403, "no link names this address");
    balancer.simulated_refused_link();
    let (status, won) = ask(&peer);
    assert_eq!(status, 200, "{won}");
    assert_eq!(won["claimed_by_host"], "linked.example.org");
    // Forwarded claims have their own bounded workers.
    server.active_backlog_claims.store(2, std::sync::atomic::Ordering::SeqCst);
    let (status, busy) = ask(&peer);
    assert_eq!((status, &busy["error"]["code"]), (429, &json!("backlog_claim_busy")));
    server.active_backlog_claims.store(0, std::sync::atomic::Ordering::SeqCst);
    // Full dispatch slots do not hold up claims.
    server.active_peer_dispatches.store(2, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(ask(&peer).0, 409);
    // A peer session cannot use the local route.
    assert_ne!(send(&post(&format!("/v1/backlog/{id}/release"), &peer, br#"{"force":true}"#)).0, 200);
    server.active_peer_dispatches.store(0, std::sync::atomic::Ordering::SeqCst);
    set(json!({"backlog_main": "linked.example.org"}));
    assert_eq!(ask(&peer).0, 503);
    let (status, refused) = send(&post("/v1/backlog/claim-next", &auth(&format!("Bearer {TOKEN}")), br#"{"worker_id":"w"}"#));
    assert_eq!((status, &refused["error"]["code"]), (503, &json!("main_unreachable")));
}
