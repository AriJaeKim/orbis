#[test]
fn dashboard_snapshot_requires_bearer_before_method_and_rejects_non_get_head_with_405() {
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let mut flipped = TOKEN.to_owned().into_bytes();
    flipped[0] = b'f';
    let flipped = String::from_utf8(flipped).unwrap();

    // Missing or invalid credentials return 401 before method or state handling.
    for extra in [
        String::new(),
        auth(&format!("Bearer {flipped}")),
        auth(&format!("Basic {TOKEN}")),
        auth("Bearer"),
    ] {
        let r = send_auth(&get("/v1/dashboard/snapshot", &extra));
        assert_unauthorized(&r, &format!("GET {extra:?}"));
        let text = String::from_utf8_lossy(&r.to_bytes()).into_owned();
        assert!(!text.contains(TOKEN) && !text.contains(&flipped));
    }

    // Unauthenticated HEAD returns 401 with empty body and WWW-Authenticate.
    let head_unauth = send_auth(b"HEAD /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(head_unauth.status, 401);
    assert!(head_unauth.body.is_empty());
    assert_eq!(head_unauth.header("www-authenticate"), Some("Bearer"));

    // Unauthenticated POST returns 401 (auth precedes method check).
    let post_unauth = send_auth(b"POST /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_unauthorized(&post_unauth, "unauthenticated POST");

    // Authenticated non-GET/HEAD methods return 405 with Allow: GET, HEAD.
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS", "TRACE", "get"] {
        let raw =
            format!("{method} /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        let r = send_auth(raw.as_bytes());
        assert_eq!(r.status, 405, "{method}");
        assert_eq!(r.header("allow"), Some(ALLOW), "{method}");
        assert_eq!(r.header("cache-control"), Some("no-store"), "{method}");
        assert_eq!(code(&r), "method_not_allowed", "{method}");
    }

    // Body validation follows auth and method checks for the live socket path.
    let put_body_unauth = send_auth(
        b"PUT /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 1\r\n\r\nx",
    );
    assert_unauthorized(&put_body_unauth, "unauthenticated PUT with 1-byte body");

    let put_body_auth_raw = format!(
        "PUT /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: 1\r\n\r\nx"
    );
    let put_body_auth = send_auth(put_body_auth_raw.as_bytes());
    assert_eq!(
        put_body_auth.status, 405,
        "authenticated PUT with 1-byte body"
    );
    assert_eq!(put_body_auth.header("allow"), Some(ALLOW));
    assert_eq!(put_body_auth.header("cache-control"), Some("no-store"));
    assert_eq!(code(&put_body_auth), "method_not_allowed");
}

#[test]
fn dashboard_snapshot_interleaved_heartbeat_has_zero_torn_reads() {
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let addr = server.local_addr().unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));

    let client = std::thread::spawn(move || {
        let fetch_json = |path: &str| -> Value {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n").as_bytes())
                .unwrap();
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap();
            assert!(
                out.starts_with(b"HTTP/1.1 200 OK\r\n"),
                "{path}: {}",
                String::from_utf8_lossy(&out)
            );
            let split = out
                .windows(HEAD_END.len())
                .position(|w| w == HEAD_END)
                .unwrap();
            serde_json::from_slice(&out[split + HEAD_END.len()..]).unwrap()
        };

        let snap1 = fetch_json("/v1/dashboard/snapshot");
        let snap2 = fetch_json("/v1/dashboard/snapshot");
        let snap3 = fetch_json("/v1/dashboard/snapshot");
        // Separate calls across a heartbeat boundary demonstrate the torn-read hazard
        // that /v1/dashboard/snapshot eliminates.
        let split_status = fetch_json("/v1/status");
        let split_pacing = fetch_json("/v1/pacing");
        ([snap1, snap2, snap3], split_status, split_pacing)
    });

    let p = providers();
    let mut generation: u64 = 1;
    let make_status = |g: u64| {
        json!({
            "generation": g,
            "weekly_pct": (g as f64) * 10.0,
            "weekly_elapsed_pct": (g as f64) * 5.0,
            "session_pct": (g as f64) * 3.0,
            "level": format!("gen-{g}"),
            "pace_line": format!("pace-gen-{g}"),
            "snapshot_at": format!("2026-12-05T20:59:0{g}+00:00"),
            "updated_at": format!("2026-12-05T20:59:1{g}+00:00"),
        })
    };
    let deadline = Instant::now() + Duration::from_secs(4);
    while !client.is_finished() && Instant::now() < deadline {
        let st = make_status(generation);
        let snap = Snapshot {
            status: &st.into(),
            providers: &p,
        };
        if server.serve_one(&snap).unwrap() {
            // Simulate a heartbeat advancing to the next generation between requests.
            generation += 1;
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    let (snapshots, split_status, split_pacing) = client.join().unwrap();
    for (idx, snap_body) in snapshots.iter().enumerate() {
        let expected_gen = (idx + 1) as u64;
        assert_eq!(snap_body["schema_version"], SCHEMA_VERSION);
        assert!(DateTime::parse_from_rfc3339(snap_body["captured_at"].as_str().unwrap()).is_ok());
        assert_eq!(snap_body["status"]["generation"], expected_gen);
        assert_eq!(
            snap_body["pacing"]["level"], snap_body["status"]["level"],
            "gen {expected_gen}: level mismatch"
        );
        assert_eq!(
            snap_body["pacing"]["pace_line"], snap_body["status"]["pace_line"],
            "gen {expected_gen}: pace_line mismatch"
        );
        assert_eq!(
            snap_body["pacing"]["weekly_pct"], snap_body["status"]["weekly_pct"],
            "gen {expected_gen}: weekly_pct mismatch"
        );
        assert_eq!(
            snap_body["pacing"]["snapshot_at"], snap_body["status"]["snapshot_at"],
            "gen {expected_gen}: snapshot_at mismatch"
        );
        assert_eq!(snap_body["pacing"]["level"], format!("gen-{expected_gen}"));
    }

    // Confirm the heartbeat actually interleaved between separate calls (gen 4 vs gen 5).
    assert_eq!(split_status["status"]["level"], "gen-4");
    assert_eq!(split_pacing["pacing"]["level"], "gen-5");
}
