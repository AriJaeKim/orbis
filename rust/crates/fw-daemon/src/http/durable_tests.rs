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
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let raw=post("/v1/delegates",&hdr,br#"{"client_request_id":"lost.reply","parent_thread_id":"main-console","provider":"codex","model":"gpt-5.3-codex","prompt":"one task"}"#);
    let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    client.write_all(&raw).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    let snap = Snapshot {
        status: &status(),
        providers: &providers(),
    };
    assert!(server.serve_one_with_sessions(&snap, Some(&svc)).unwrap());
    drop(client); // Intentionally discard the entire response.
    let (status, reply) = balance_request(&server, &svc, &raw);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["replayed"], true);
    let runs = stub.recorded_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(reply["delegate"]["id"], runs[0].run_id);
}
