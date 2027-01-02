#[test]
fn local_llm_probe_leaves_dispatch_free_and_bounds_workers() {
    let dir = crate::storage::tests::temp_root("fw-local-llm-worker");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let config = json!({"port": listener.local_addr().unwrap().port()});
    std::fs::write(dir.join("local-llm.json"), config.to_string()).unwrap();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_live_services(crate::live_routes::LiveServices::new().with_fw_dir(&dir));
    let snap = Snapshot {
        status: &status().into(),
        providers: &providers(),
    };
    let send = |path| {
        let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client
            .write_all(&get(path, &auth(&format!("Bearer {TOKEN}"))))
            .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        client
    };
    let read = |mut client: TcpStream| {
        let mut raw = String::new();
        client.read_to_string(&mut raw).unwrap();
        raw
    };
    // Leave the health request unanswered until another endpoint has replied.
    let first = send("/v1/local-llm/status");
    assert!(read(send("/v1/health")).starts_with("HTTP/1.1 200"));
    assert!(read(send("/v1/local-llm/status")).contains("local_llm_busy"));
    drop(listener);
    assert!(read(first).starts_with("HTTP/1.1 200"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn local_llm_routes_require_bearer_and_scope_browser_credentials() {
    let dir = crate::storage::tests::temp_root("fw-local-llm-http");
    let status = status();
    let providers = providers();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_live_services(crate::live_routes::LiveServices::new().with_fw_dir(&dir))
        .with_web_host(WebHostConfig::new().with_web_ui_index_path(dir.join("index.html")));
    let request = |method: &str, path: &str, headers: &str, body: &[u8]| {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: {}\r\n\r\n",
            body.len()
        )
        .unwrap();
        socket.write_all(body).unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut raw = String::new();
        socket.read_to_string(&mut raw).unwrap();
        // write_response signals EOF before the worker drops its only slot.
        // Wait for release so the next auth check cannot race with teardown.
        let deadline = Instant::now() + Duration::from_secs(3);
        while server.active_local_llm.load(Ordering::Acquire) != 0 {
            assert!(
                Instant::now() < deadline,
                "local LLM worker did not release its slot"
            );
            std::thread::yield_now();
        }
        raw
    };
    const STATUS: &str = "/v1/local-llm/status";
    const START: &str = "/v1/local-llm/start";
    const STOP: &str = "/v1/local-llm/stop";
    const CONFIG: &str = "/v1/local-llm/config";
    let legacy_cookie = bearer().legacy_browser_cookie();
    let cookie = format!("Cookie: fw_session={legacy_cookie}\r\n");
    let primary = auth(&format!("Bearer {TOKEN}"));
    for (method, path) in [
        ("GET", STATUS),
        ("POST", START),
        ("POST", STOP),
        ("PUT", CONFIG),
    ] {
        assert!(request(method, path, "", b"").starts_with("HTTP/1.1 401"));
        if path != STATUS {
            assert!(request(method, path, &cookie, b"").starts_with("HTTP/1.1 401"));
        }
    }
    let guard = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = guard.local_addr().unwrap().port();
    drop(guard);
    let config = serde_json::to_vec(&json!({ "port": port, "alias": "fixture" })).unwrap();
    assert!(request("PUT", CONFIG, &primary, &config).starts_with("HTTP/1.1 200"));
    let browser_status = request("GET", STATUS, &cookie, b"");
    assert!(browser_status.starts_with("HTTP/1.1 200"));
    let scoped = browser_status
        .lines()
        .find_map(|line| line.strip_prefix("X-Orbis-Local-LLM-Bearer: "))
        .unwrap();
    assert_ne!(scoped, TOKEN);
    let scoped_header = auth(&format!("Bearer {scoped}"));
    assert!(request("PUT", CONFIG, &scoped_header, &config).starts_with("HTTP/1.1 401"));
    let cross = format!("{scoped_header}{cookie}Origin: http://localhost:7778\r\n");
    assert!(request("PUT", CONFIG, &cross, &config).starts_with("HTTP/1.1 403"));
    let browser = format!("{scoped_header}{cookie}Origin: http://localhost\r\n");
    assert!(request("GET", "/v1/providers/auth", &browser, b"").starts_with("HTTP/1.1 401"));
    assert!(request("PUT", CONFIG, &browser, &config).starts_with("HTTP/1.1 200"));
    assert!(request("GET", START, &primary, b"").starts_with("HTTP/1.1 405"));
    assert!(request("POST", START, &primary, b"x").starts_with("HTTP/1.1 413"));
    assert!(request("POST", STOP, &browser, b"").contains("\"status\":\"stopped\""));
    std::fs::remove_dir_all(dir).unwrap();
}
