#[test]
fn durable_delegate_twenty_concurrent_retries() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let request = |prompt: &str| {
        post(
            "/v1/delegates",
            &hdr,
            json!({
                "parent_thread_id":"main-console","provider":"codex","model":"gpt-5.3-codex",
                "prompt":prompt,"client_request_id":"retry.one"
            })
            .to_string()
            .as_bytes(),
        )
    };
    let raw = request("Same request");
    const CLIENTS: usize = 20;
    let barrier = std::sync::Barrier::new(CLIENTS);
    let replies = std::thread::scope(|s| {
        let handles: Vec<_> = (0..CLIENTS)
            .map(|_| {
                s.spawn(|| {
                    barrier.wait();
                    send_session(Some(&svc), &raw)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    let runs = stub.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(replies.iter().filter(|r| r.status == 201).count(), 1);
    for r in replies {
        assert!((200..=202).contains(&r.status), "{:?}", body(&r));
        let b = body(&r);
        let id = b["delegate"]["id"]
            .as_str()
            .or_else(|| b["run_id"].as_str());
        assert_eq!(id, Some(runs[0].run_id.as_str()));
    }
    drop(svc);
    let restarted = SessionService::new(
        crate::threads::ThreadStore::open(&root).unwrap(),
        stub.clone(),
    );
    assert_eq!(
        body(&send_session(Some(&restarted), &raw))["delegate"]["id"],
        runs[0].run_id
    );
    assert_eq!(
        send_session(Some(&restarted), &request("Other request")).status,
        409
    );
    assert_eq!(stub.recorded_runs().len(), 1);
}

#[test]
fn durable_delegate_response_dropped_on_loopback() {
    let (_root, svc, stub) = session_harness();
    let svc = Arc::new(svc);
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let raw=post("/v1/delegates",&hdr,br#"{"client_request_id":"lost.reply","parent_thread_id":"main-console","provider":"codex","model":"gpt-5.3-codex","prompt":"one task"}"#);
    let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    client.write_all(&raw).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    let snap = Snapshot {
        status: &live_delegate_status(),
        providers: &providers(),
    };
    assert!(server.serve_one_with_sessions(&snap, Some(&svc)).unwrap());
    drop(client); // Intentionally discard the entire response.
    let (status, reply) = balance_request(&server, &svc, &raw);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["replayed"], true);
    assert_eq!(reply["routing"]["provider"], "codex");
    let runs = stub.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(reply["delegate"]["id"], runs[0].run_id);
}

#[test]
fn durable_delegate_competing_keys_cannot_replay_the_same_explicit_id() {
    let (_, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let request = |key: &str| {
        post(
            "/v1/delegates",
            &hdr,
            json!({
                "id":"same-id", "parent_thread_id":"main-console","provider":"codex",
                "model":"gpt-5.3-codex","prompt":key,"client_request_id":key
            })
            .to_string()
            .as_bytes(),
        )
    };
    let barrier = std::sync::Barrier::new(2);
    let send = |key| {
        barrier.wait();
        send_session(Some(&svc), &request(key)).status
    };
    let (a, b) = std::thread::scope(|s| {
        let first = s.spawn(|| send("first"));
        let second = send("second");
        (first.join().unwrap(), second)
    });
    assert!(matches!((a, b), (201, 409) | (409, 201)));
    for (key, status) in [("first", a), ("second", b)] {
        let replay = send_session(Some(&svc), &request(key));
        if status == 409 {
            assert_eq!(replay.status, 409);
            assert!(body(&replay).get("delegate").is_none());
        } else {
            assert_eq!(body(&replay)["replayed"], true);
        }
    }
    assert_eq!(stub.recorded_runs().len(), 1);
}

#[test]
fn durable_peer_rejection_releases_ticket_before_wire_dispatch() {
    use crate::execution_journal::{Admission, Ticket};
    let dir = crate::storage::tests::temp_root("peer-busy");
    let reserve = || {
        Ticket::begin_submitted(&dir, "delegate/parent", "retry", &"body", "child", None).unwrap()
    };
    let Admission::New(first) = reserve() else {
        panic!()
    };
    drop(PendingPeer { claim: Some(first), lookup: None });
    let Admission::New(second) = reserve() else {
        panic!()
    };
    let mut pending = PendingPeer { claim: Some(second), lookup: None };
    pending.start().unwrap().unknown().unwrap();
    drop(pending);
    assert!(matches!(reserve(), Admission::Replay(_)));
}

#[test]
fn tailnet_dispatch_confirmed_rejection_replays_without_peer_lookup() {
    use crate::execution_journal::{Admission, Ticket};

    let (dir, svc, stub) = session_harness();
    let body_bytes = br#"{"id":"peer-child","parent_thread_id":"main-console","provider":"codex","model":"gpt-6.2-sol","prompt":"Review","target_node":"auto"}"#;
    let input: CreateDelegateBody = serde_json::from_slice(body_bytes).unwrap();
    let Admission::New(ticket) = Ticket::begin_submitted(
        &dir, "delegate/main-console/id", "peer-child", &input, "peer-child", None,
    ).unwrap() else {
        panic!("expected a new receipt");
    };
    ticket.bind_peer("worker.test.ts.net", 8444, None).unwrap();
    ticket.resolve_peer(403).unwrap();
    let placement = place_delegate(
        body_bytes, &svc, &Snapshot { status: &status(), providers: &providers() },
        None, None, BalanceContext { authenticated: true, ..Default::default() }, Utc::now(),
    ).ok().unwrap();
    let DelegatePlacement::Local(response) = placement else {
        panic!("confirmed rejection should be returned directly");
    };
    assert_eq!(response.status, 403);
    let reply = body(&response);
    assert_eq!(reply["error"]["code"], "peer_dispatch_rejected");
    assert_eq!(reply["target_node"], "worker.test.ts.net");
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn delegate_placement_requires_worktree_for_explicit_write_tasks() {
    let (_, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    for task_kind in ["implementation", "fix"] {
        let request = json!({
            "parent_thread_id":"main-console", "provider":"codex", "model":"gpt-6.2-sol",
            "prompt":"Adjust the palette", "task_kind":task_kind, "isolation":"none"
        });
        let response = send_session(Some(&svc), &post("/v1/delegates", &hdr, request.to_string().as_bytes()));
        assert_eq!(response.status, 400);
        assert_eq!(body(&response)["error"]["code"], "worktree_required");
    }
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn durable_busy_peer_retry_reaches_admission_again() {
    let (root, svc, stub) = session_harness();
    let svc = Arc::new(svc);
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root);
    let peers = server.workload_balancer.as_ref().unwrap().simulated_peer();
    let server = server.with_live_services(peers);
    server
        .active_peer_dispatches
        .store(2, std::sync::atomic::Ordering::SeqCst);
    let raw = post(
        "/v1/delegates",
        &auth(&format!("Bearer {TOKEN}")),
        json!({
            "id":"peer-one", "parent_thread_id":"main-console","provider":"codex",
            "model":"gpt-5.3-codex","prompt":"work","client_request_id":"peer-retry",
            "target_node":"auto"
        })
        .to_string()
        .as_bytes(),
    );
    for _ in 0..2 {
        let (status, body) = balance_request(&server, &svc, &raw);
        assert_eq!(status, 429, "{body}");
        assert_eq!(body["error"]["code"], "peer_dispatch_busy");
    }
    assert!(stub.recorded_runs().is_empty());
}
