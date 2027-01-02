#[test]
fn token_economics_prices_missing_charges_from_local_rates_over_loopback() {
    let dir = crate::storage::tests::temp_root("fw-token-economics-rates");
    let path = dir.join("summary.json");
    let rate_path = dir.join("rates.json");
    let mut summary = crate::token_economics::tests::summary_fixture();
    let mut unpriced = summary["buckets"][0].clone();
    unpriced["costSource"] = json!("unpriced");
    unpriced["costUsd"] = json!(0.0);
    summary["buckets"]
        .as_array_mut()
        .unwrap()
        .push(unpriced.clone());
    unpriced["model"] = json!("unknown-model");
    unpriced["costUsd"] = Value::Null;
    unpriced["cacheSavingsUsd"] = Value::Null;
    unpriced["categoryCostUsd"] = Value::Null;
    unpriced.as_object_mut().unwrap().remove("costSource");
    summary["buckets"].as_array_mut().unwrap().push(unpriced);
    std::fs::write(&path, summary.to_string()).unwrap();
    std::fs::write(
        &rate_path,
        json!({
            "example/model-1.2": {
                "input_cost_per_token": 0.0625,
                "output_cost_per_token": 0.125,
                "cache_read_input_token_cost": 0.03125,
            }
        })
        .to_string(),
    )
    .unwrap();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_token_economics_summary(Some(path.clone()), Some(rate_path.clone()));
    let status = status();
    let providers = providers();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let request = || {
        server.token_economics_cache().wait_for_idle();
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .write_all(&get(
                "/v1/token-economics",
                &auth(&format!("Bearer {TOKEN}")),
            ))
            .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        let (head, body) = wire.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        serde_json::from_str::<Value>(body).unwrap()
    };
    let payload = request();
    assert_eq!(payload["processed_tokens"], 420);
    assert_eq!(payload["unpriced_tokens"], 140);
    assert_eq!(payload["cost_complete"], false);
    assert!(payload["total_cost_usd"].is_null());
    assert_eq!(payload["by_model"][0]["totals"]["total_cost_usd"], 17.375);
    assert!(payload["by_model"][1]["totals"]["total_cost_usd"].is_null());

    // A rate update must invalidate the cached projection even if usage is unchanged.
    std::fs::remove_file(rate_path).unwrap();
    server.refresh_token_economics();
    let payload = request();
    assert_eq!(payload["unpriced_tokens"], 280);
    assert!(payload["by_model"][0]["totals"]["total_cost_usd"].is_null());
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn token_economics_requires_bearer_and_serves_get_and_head_over_loopback() {
    const PATH: &str = "/v1/token-economics";
    let header = auth(&format!("Bearer {TOKEN}"));
    let response = send(&get(PATH, &header));
    assert_unauthorized(&response, "no configured bearer");
    assert_unauthorized(&send_auth(&get(PATH, "")), "no authorization header");
    assert_unauthorized(
        &send_auth(&get(PATH, &auth("Bearer invalid"))),
        "wrong bearer",
    );
    let unavailable = send_auth(&get(PATH, &header));
    assert_eq!(unavailable.status, 200);
    assert_eq!(body(&unavailable)["available"], false);
    assert_eq!(body(&unavailable).get("cache_hit_pct"), Some(&Value::Null));

    let dir = crate::storage::tests::temp_root("fw-token-economics-http");
    let path = dir.join("summary.json");
    let summary = crate::token_economics::tests::summary_fixture();
    std::fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_token_economics_summary(Some(path.clone()), None);
    server.token_economics_cache().wait_for_idle();
    let status = status();
    let providers = providers();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let request = |method: &str, authorization: &str| {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "{method} {PATH} HTTP/1.1\r\nHost: localhost\r\n{authorization}\r\n"
        )
        .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        wire
    };
    let unauthorized = request("HEAD", "");
    assert!(unauthorized.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
    assert!(unauthorized.ends_with("\r\n\r\n"));
    let post = request("POST", &header);
    assert!(post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
    assert!(post.contains("Allow: GET, HEAD\r\n"));

    let get = request("GET", &header);
    assert!(get.starts_with("HTTP/1.1 200 OK\r\n"));
    let (headers, payload) = get.split_once("\r\n\r\n").unwrap();
    assert!(headers.contains("Cache-Control: no-store"));
    let projected: Value = serde_json::from_str(payload).unwrap();
    assert_eq!(projected["available"], true);
    assert_eq!(projected["processed_tokens"], 140);
    let head = request("HEAD", &header);
    assert_eq!(head, format!("{headers}\r\n\r\n"));

    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn token_economics_unchanged_generation_performs_zero_additional_reads_across_30_requests() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PATH: &str = "/v1/token-economics";
    let header = auth(&format!("Bearer {TOKEN}"));
    let dir = crate::storage::tests::temp_root("fw-token-econ-30-reads");
    let path = dir.join("summary.json");
    let summary = crate::token_economics::tests::summary_fixture();
    std::fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();

    let read_count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&read_count);
    let cache = Arc::new(
        crate::token_economics::TokenEconomicsCache::spawn_with_reader(
            Some(path.clone()),
            None,
            Box::new(move |p| {
                counter.fetch_add(1, Ordering::SeqCst);
                crate::storage::read(p, 2 * 1024 * 1024)
            }),
        ),
    );
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_token_economics_cache(cache);
    server.token_economics_cache().wait_for_idle();
    assert_eq!(read_count.load(Ordering::SeqCst), 1);

    let mut status = status();
    status["snapshot_at"] = json!(Utc::now().to_rfc3339());
    let providers = providers();
    let snap = Snapshot {
        status: &status.clone().into(),
        providers: &providers,
    };
    for _ in 0..30 {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "GET {PATH} HTTP/1.1\r\nHost: localhost\r\n{header}\r\n"
        )
        .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        assert!(wire.starts_with("HTTP/1.1 200 OK\r\n"));
        let (_, payload) = wire.split_once("\r\n\r\n").unwrap();
        let projected: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(projected["available"], true);
        assert_eq!(projected["processed_tokens"], 140);
    }
    server.token_economics_cache().wait_for_idle();
    assert_eq!(read_count.load(Ordering::SeqCst), 1);

    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn token_economics_slow_refresh_does_not_block_ready_over_loopback() {
    let header = auth(&format!("Bearer {TOKEN}"));
    let dir = crate::storage::tests::temp_root("fw-token-econ-slow-ready");
    let path = dir.join("summary.json");
    let summary = crate::token_economics::tests::summary_fixture();
    let bytes = serde_json::to_vec(&summary).unwrap();
    std::fs::write(&path, &bytes).unwrap();

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let cache = Arc::new(
        crate::token_economics::TokenEconomicsCache::spawn_with_reader(
            Some(path.clone()),
            None,
            Box::new(move |p| {
                let _ = started_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
                crate::storage::read(p, 2 * 1024 * 1024)
            }),
        ),
    );
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_token_economics_cache(cache);
    struct ReleaseOnDrop(Option<std::sync::mpsc::Sender<()>>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    let mut release_guard = ReleaseOnDrop(Some(release_tx));
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("background refresh should start");

    let mut status = status();
    status["snapshot_at"] = json!(Utc::now().to_rfc3339());
    let providers = providers();
    let snap = Snapshot {
        status: &status.clone().into(),
        providers: &providers,
    };
    let send_loopback = |req_path: &str| {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "GET {req_path} HTTP/1.1\r\nHost: localhost\r\n{header}\r\n"
        )
        .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        wire
    };

    // While refresh is in flight, /v1/token-economics serves startup unavailable shape immediately.
    let startup = send_loopback("/v1/token-economics");
    assert!(startup.starts_with("HTTP/1.1 200 OK\r\n"));
    let (_, startup_payload) = startup.split_once("\r\n\r\n").unwrap();
    let startup_json: Value = serde_json::from_str(startup_payload).unwrap();
    assert_eq!(startup_json, crate::token_economics::unavailable_value());

    // /v1/ready responds well under 150ms while the refresh is blocked.
    let t0 = std::time::Instant::now();
    let ready = send_loopback("/v1/ready");
    let elapsed = t0.elapsed();
    assert!(ready.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(
        elapsed < Duration::from_millis(150),
        "/v1/ready took {elapsed:?} while token_economics refresh was blocked"
    );

    if let Some(tx) = release_guard.0.take() {
        tx.send(()).unwrap();
    }
    server.token_economics_cache().wait_for_idle();
    let after = send_loopback("/v1/token-economics");
    let (_, after_payload) = after.split_once("\r\n\r\n").unwrap();
    let after_json: Value = serde_json::from_str(after_payload).unwrap();
    assert_eq!(after_json["available"], true);
    assert_eq!(after_json["processed_tokens"], 140);

    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn token_economics_corrupt_json_replacement_publishes_unavailable_shape() {
    const PATH: &str = "/v1/token-economics";
    let header = auth(&format!("Bearer {TOKEN}"));
    let dir = crate::storage::tests::temp_root("fw-token-econ-corrupt");
    let path = dir.join("summary.json");
    let summary = crate::token_economics::tests::summary_fixture();
    std::fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();

    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_token_economics_summary(Some(path.clone()), None);
    server.token_economics_cache().wait_for_idle();

    let mut status = status();
    status["snapshot_at"] = json!(Utc::now().to_rfc3339());
    let providers = providers();
    let snap = Snapshot {
        status: &status.clone().into(),
        providers: &providers,
    };
    let get_body = || {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "GET {PATH} HTTP/1.1\r\nHost: localhost\r\n{header}\r\n"
        )
        .unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        assert!(wire.starts_with("HTTP/1.1 200 OK\r\n"));
        let (_, payload) = wire.split_once("\r\n\r\n").unwrap();
        serde_json::from_str::<Value>(payload).unwrap()
    };

    assert_eq!(get_body()["available"], true);

    std::fs::write(&path, b"{corrupt").unwrap();
    server.refresh_token_economics();
    server.token_economics_cache().wait_for_idle();
    assert_eq!(get_body(), crate::token_economics::unavailable_value());

    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
