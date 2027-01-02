#[test]
fn worktree_prune_requires_auth_and_reports_preview() {
    let f = crate::worktrees::tests::TempGitFixture::new("fw-http-prune");
    let s = WorktreeService::new(&f.worktree_root, &f.repo).unwrap();
    std::fs::create_dir(f.worktree_root.join("empty")).unwrap();
    let send =
        |hdr: &str, data: &[u8]| send_worktree(Some(&s), &post("/v1/worktrees/prune", hdr, data));
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let preview = br#"{"dry_run":true,"min_idle_secs":60}"#;
    assert_eq!(send("", preview).status, 401);
    assert_eq!(send(&hdr, b"{}").status, 400);
    for value in ["null", "0", "59", "2592001"] {
        let data = format!(r#"{{"dry_run":true,"min_idle_secs":{value}}}"#);
        assert_eq!(send(&hdr, data.as_bytes()).status, 400);
    }
    let response = send(&hdr, preview);
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["candidates"], json!([]));
    assert!(f.worktree_root.join("empty").exists());
}

#[test]
fn worktree_prune_rejects_cookie_in_preflight_and_handler() {
    let token = bearer();
    let legacy = token.legacy_browser_cookie();
    let cookie = format!("Cookie: fw_session={legacy}\r\n");
    let raw = post("/v1/worktrees/prune", &cookie, br#"{"dry_run":false}"#);
    let head = parse_head(&raw).unwrap();
    assert!(authorized(&head, &token, true));
    assert!(matches!(
        preflight_head(&head, Some(&token), false, false, true, false),
        Err(response) if response.status == 401
    ));
    assert_eq!(
        respond_worktree(Resource::WorktreePrune, &head, None, Some(&token), true).status,
        401
    );
}

#[test]
fn worktree_prune_spawn_failure_returns_503() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (stream, _) = listener.accept().unwrap();
    dispatch_prune(stream.into(), |_| Err(io::ErrorKind::WouldBlock.into()));
    let mut wire = String::new();
    client.read_to_string(&mut wire).unwrap();
    assert!(wire.starts_with("HTTP/1.1 503"));
    assert!(wire.contains("prune_at_capacity"));
}

#[test]
fn worktree_prune_worker_is_bounded_and_delete_resolves_id() {
    let f = crate::worktrees::tests::TempGitFixture::new("fw-http-prune-worker");
    let svc = WorktreeService::new(&f.worktree_root, &f.repo).unwrap();
    svc.create("prune", "feat/prune", None, None).unwrap();
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let exchange = |raw: &[u8]| {
        let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.write_all(raw).unwrap();
        let snap = Snapshot {
            status: &status().into(),
            providers: &providers(),
        };
        assert!(
            server
                .serve_one_with_services(&snap, None, Some(&svc))
                .unwrap()
        );
        let mut wire = String::new();
        client.read_to_string(&mut wire).unwrap();
        wire
    };
    let slot = try_acquire_slot(&server.active_prunes, 1).unwrap();
    for body in [br#"{"dry_run":true}"#.as_slice(), br#"{"dry_run":false}"#] {
        assert!(exchange(&post("/v1/worktrees/prune", &hdr, body)).contains("prune_at_capacity"));
    }
    drop(slot);
    assert!(
        exchange(&post("/v1/worktrees/prune", &hdr, br#"{"dry_run":true}"#))
            .starts_with("HTTP/1.1 200")
    );
    assert!(svc.last_prune().is_some());
    assert!(exchange(&delete_req("/v1/worktrees/prune", &hdr)).starts_with("HTTP/1.1 200"));
    assert!(!f.worktree_root.join("prune").exists());
}
