#[test]
fn dispatch_evaluate_requires_bearer_before_method_and_body_checks() {
    let st = dispatch_status(20.0, 20.0, 20.0);
    let prov = json!({});
    let oversized = vec![b'a'; MAX_DISPATCH_EVAL_BODY_BYTES + 1];
    let huge_cl_headers_only = format!(
        "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
        MAX_BODY_BYTES + 1000
    );

    for raw in [
        get("/v1/dispatch/evaluate", ""),
        post(
            "/v1/dispatch/evaluate",
            "",
            br#"{"task_kind":"fix","risk_level":"low"}"#,
        ),
        post(
            "/v1/dispatch/evaluate",
            &auth("Bearer wrong-token"),
            br#"{"unknown":true}"#,
        ),
        post("/v1/dispatch/evaluate", "", b"{not-json"),
        post("/v1/dispatch/evaluate", "", &oversized),
        huge_cl_headers_only.into_bytes(),
    ] {
        let r = send_dispatch(&st, &prov, &raw);
        assert_unauthorized(&r, &String::from_utf8_lossy(&raw[..raw.len().min(80)]));
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }
}

#[test]
fn dispatch_evaluate_enforces_post_method_and_strict_bounded_json() {
    let st = dispatch_status(20.0, 20.0, 20.0);
    let prov = json!({});
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // Non-POST returns 405 with Allow: POST and Cache-Control: no-store.
    for method in ["GET", "HEAD", "DELETE", "PUT"] {
        let raw =
            format!("{method} /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        let r = send_dispatch(&st, &prov, raw.as_bytes());
        assert_eq!(r.status, 405, "{method}");
        assert_eq!(r.header("allow"), Some("POST"), "{method}");
        assert_eq!(r.header("cache-control"), Some("no-store"), "{method}");
    }

    // Empty body -> 400 empty_body.
    let r = send_dispatch(&st, &prov, &post("/v1/dispatch/evaluate", &hdr, b""));
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "empty_body");
    assert_eq!(r.header("cache-control"), Some("no-store"));

    // Invalid JSON -> 400 invalid_json.
    let r = send_dispatch(&st, &prov, &post("/v1/dispatch/evaluate", &hdr, b"{bad"));
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "invalid_json");

    // Duplicate JSON keys -> 400 invalid_json.
    let r = send_dispatch(
        &st,
        &prov,
        &post(
            "/v1/dispatch/evaluate",
            &hdr,
            br#"{"task_kind":"fix","task_kind":"review","risk_level":"low"}"#,
        ),
    );
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "invalid_json");

    // Unknown field -> 400 invalid_request.
    let r = send_dispatch(
        &st,
        &prov,
        &post(
            "/v1/dispatch/evaluate",
            &hdr,
            br#"{"task_kind":"fix","risk_level":"low","extra_field":1}"#,
        ),
    );
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "invalid_request");

    // Body > 16 KiB -> 413 payload_too_large.
    let too_big = format!(
        "{{\"task_kind\":\"fix\",\"risk_level\":\"low\",\"touched_paths\":[\"{}\"]}}",
        "a".repeat(MAX_DISPATCH_EVAL_BODY_BYTES)
    );
    assert!(too_big.len() > MAX_DISPATCH_EVAL_BODY_BYTES);
    let r = send_dispatch(
        &st,
        &prov,
        &post("/v1/dispatch/evaluate", &hdr, too_big.as_bytes()),
    );
    assert_eq!(r.status, 413);
    assert_eq!(code(&r), "payload_too_large");
    assert_eq!(r.header("cache-control"), Some("no-store"));
}

#[test]
fn dispatch_evaluate_http_routing_escalation_reserve_blind_review_and_fail_closed() {
    let prov = json!({});
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // 1. High-risk path auto-escalation (`updater.rs` -> flagship `high`).
    let st = dispatch_status(15.0, 40.0, 50.0);
    let r = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"fix","risk_level":"low","scope_size":"small","touched_paths":["rust/crates/fw-daemon/src/updater.rs"]}"#,
            ),
        );
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let b = body(&r);
    assert_eq!(b["schema_version"], SCHEMA_VERSION);
    assert_eq!(b["action"], "approval_required");
    assert_eq!(b["allowed"], false);
    assert_eq!(b["escalated_risk"], true);
    assert_eq!(b["effective_risk"], "high");
    assert_eq!(b["provider"], "claude");
    assert_eq!(b["model"], "claude-opus-5-6");
    assert_eq!(b["effort"], "high");

    // 2. Mechanical small fix -> lightweight instead of flagship.
    let st_mech = dispatch_status(55.0, 60.0, 12.0);
    let r = send_dispatch(
        &st_mech,
        &prov,
        &post(
            "/v1/dispatch/evaluate",
            &hdr,
            br#"{"task_kind":"mechanical","risk_level":"low","scope_size":"small"}"#,
        ),
    );
    assert_eq!(r.status, 200);
    let b = body(&r);
    assert_eq!(b["allowed"], true);
    assert_eq!(b["escalated_risk"], false);
    assert_eq!(b["provider"], "antigravity");
    assert_eq!(b["model"], "gemini-4-hydrogen");
    assert_eq!(b["effort"], "low");
    assert_ne!(b["model"], "gemini-4-blocked");

    // 3. All workers stop at 85% on either window.
    let st_reserve = dispatch_status(87.0, 90.0, 86.0);
    let r_impl = send_dispatch(
        &st_reserve,
        &prov,
        &post(
            "/v1/dispatch/evaluate",
            &hdr,
            br#"{"task_kind":"implementation","risk_level":"medium"}"#,
        ),
    );
    assert_eq!(r_impl.status, 200);
    let b_impl = body(&r_impl);
    assert_eq!(b_impl["allowed"], false);
    assert_eq!(b_impl["reason"], "hard_cap");
    assert!(b_impl["provider"].is_null());

    // 4. A capped blind reviewer cannot switch families.
    let r_blind = send_dispatch(
            &st_reserve,
            &prov,
            &post(
                "/v1/dispatch/evaluate",
                &hdr,
                br#"{"task_kind":"blind_review","risk_level":"medium","author_provider":"antigravity","reviewer_family":"claude"}"#,
            ),
        );
    assert_eq!(r_blind.status, 200);
    let b_blind = body(&r_blind);
    assert_eq!(b_blind["allowed"], false);
    assert_eq!(b_blind["reason"], "hard_cap");
    assert!(b_blind["fallback"].is_null());

    // 5. Unknown/stale meters fail closed (never treated as 0%).
    let st_unknown = json!({
        "meters": {
            "claude": { "ok": false, "error": "stale", "stale": true },
            "codex": { "ok": true, "stale": true, "five_hour": { "pct": 1.0 } },
            "gemini": { "ok": true, "stale": false, "source": "demo", "primary": { "pct": 0.0, "window_min": 300 } }
        }
    });
    let r_unk = send_dispatch(
        &st_unknown,
        &prov,
        &post(
            "/v1/dispatch/evaluate",
            &hdr,
            br#"{"task_kind":"fix","risk_level":"low","scope_size":"small"}"#,
        ),
    );
    assert_eq!(r_unk.status, 200);
    let b_unk = body(&r_unk);
    assert_eq!(b_unk["allowed"], false);
    assert!(b_unk["provider"].is_null());

    // 6. Critical host RAM embedded in status fails closed.
    let mut st_ram = dispatch_status(10.0, 10.0, 10.0);
    st_ram["host"] = json!({ "memory": { "used_percent": 93.5 } });
    let r_ram = send_dispatch(
        &st_ram,
        &prov,
        &post(
            "/v1/dispatch/evaluate",
            &hdr,
            br#"{"task_kind":"fix","risk_level":"low","scope_size":"small"}"#,
        ),
    );
    assert_eq!(r_ram.status, 200);
    assert_eq!(body(&r_ram)["allowed"], false);
    assert_eq!(body(&r_ram)["reason"], "host_ram_critical");
}

#[test]
fn read_request_head_stops_at_header_terminator_leaving_body_unread() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();

    // Case 1: headers + body in a single TCP write within one READ_CHUNK.
    let head =
        b"POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 27\r\n\r\n";
    let payload = br#"{"task_kind":"fix","x":123}"#;
    let mut combined = Vec::with_capacity(head.len() + payload.len());
    combined.extend_from_slice(head);
    combined.extend_from_slice(payload);

    let mut client = TcpStream::connect(addr).unwrap();
    let (server_stream, _) = listener.accept().unwrap();
    let mut server_stream = crate::tls::HttpStream::from(server_stream);
    client.write_all(&combined).unwrap();
    client.flush().unwrap();

    let until = Instant::now() + Duration::from_secs(2);
    let got_head = read_request_head(&mut server_stream, until).unwrap();
    assert_eq!(got_head, head);

    let mut remaining_body = vec![0u8; payload.len()];
    server_stream.read_exact(&mut remaining_body).unwrap();
    assert_eq!(remaining_body, payload);

    // Case 2: `\r\n\r\n` straddling a READ_CHUNK boundary.
    let mut split_head = b"POST /v1/dispatch/evaluate HTTP/1.1\r\nX-Pad: ".to_vec();
    let pad_len = READ_CHUNK - split_head.len() - 2; // ends with `\r\n` at byte READ_CHUNK
    split_head.extend(std::iter::repeat_n(b'a', pad_len));
    split_head.extend_from_slice(b"\r\n\r\n");
    let split_body = b"UNTOUCHED_BODY";
    let mut split_combined = split_head.clone();
    split_combined.extend_from_slice(split_body);

    let mut client2 = TcpStream::connect(addr).unwrap();
    let (server_stream2, _) = listener.accept().unwrap();
    let mut server_stream2 = crate::tls::HttpStream::from(server_stream2);
    client2.write_all(&split_combined).unwrap();
    client2.flush().unwrap();

    let got_split_head = read_request_head(&mut server_stream2, until).unwrap();
    assert_eq!(got_split_head, split_head);

    let mut got_split_body = vec![0u8; split_body.len()];
    server_stream2.read_exact(&mut got_split_body).unwrap();
    assert_eq!(got_split_body, split_body);
}

#[test]
fn dispatch_evaluate_loopback_enforces_auth_method_and_16k_limit_before_reading_body() {
    let dir = crate::storage::tests::TempDir::new("dispatch-evaluate");
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_toggle_store(ToggleStore::new(dir.path()));
    let addr = server.local_addr().unwrap();
    let st = dispatch_status(20.0, 30.0, 40.0);
    let prov = json!({});
    let snap = Snapshot {
        status: &st.into(),
        providers: &prov,
    };
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // Helper: send headers + body together in a single TCP write and read the
    // preflight response. Because the server closes the socket without draining
    // unread body bytes, the OS may follow the response with a TCP RST; collect
    // all response bytes received before EOF or ConnectionReset.
    let exchange_single_write = |req_bytes: &[u8]| -> String {
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(req_bytes).unwrap();
        client.flush().unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut resp = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match client.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => resp.extend_from_slice(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                    ) && !resp.is_empty() =>
                {
                    break;
                }
                Err(e) => panic!("unexpected read error: {e}"),
            }
        }
        String::from_utf8(resp).unwrap()
    };

    // 1. Unauthenticated POST with headers + body in one TCP write -> 401 without reading body.
    let mut unauth_req =
        b"POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 20000\r\n\r\n"
            .to_vec();
    unauth_req.extend(std::iter::repeat_n(b'x', 20_000));
    let resp_401 = exchange_single_write(&unauth_req);
    assert!(
        resp_401.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
        "expected 401 before body read, got: {resp_401}"
    );
    assert!(resp_401.contains("\"code\":\"unauthorized\""));

    // 2. Authenticated GET with headers + body in one TCP write -> 405 without reading body.
    let mut wrong_method_req = format!(
        "GET /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: 100\r\n\r\n"
    )
    .into_bytes();
    wrong_method_req.extend(std::iter::repeat_n(b'y', 100));
    let resp_405 = exchange_single_write(&wrong_method_req);
    assert!(
        resp_405.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
        "expected 405 before body read, got: {resp_405}"
    );
    assert!(resp_405.contains("Allow: POST\r\n"));

    // 3. Authenticated POST with headers + 16 KiB + 1 body in one TCP write -> 413 without reading body.
    let mut over_16k_req = format!(
        "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}Content-Length: {}\r\n\r\n",
        MAX_DISPATCH_EVAL_BODY_BYTES + 1
    )
    .into_bytes();
    over_16k_req.extend(std::iter::repeat_n(b'z', MAX_DISPATCH_EVAL_BODY_BYTES + 1));
    let resp_413 = exchange_single_write(&over_16k_req);
    assert!(
        resp_413.starts_with("HTTP/1.1 413 Content Too Large\r\n"),
        "expected 413 before body read, got: {resp_413}"
    );
    assert!(resp_413.contains("\"code\":\"payload_too_large\""));

    // 4. Valid authenticated POST with headers + small body in one TCP write -> 200 OK.
    let valid_req = post(
        "/v1/dispatch/evaluate",
        &hdr,
        br#"{"task_kind":"fix","risk_level":"low","scope_size":"small"}"#,
    );
    let resp_str = exchange_single_write(&valid_req);
    assert!(
        resp_str.starts_with("HTTP/1.1 200 OK\r\n"),
        "expected 200 OK, got: {resp_str}"
    );
    assert!(resp_str.contains("\"schema_version\":1"));
}

// ---- /v1/dashboard/snapshot ----
#[test]
fn dashboard_snapshot_returns_200_no_store_and_redacted_parity_with_individual_routes() {
    let st = json!({
        "weekly_pct": 45.1,
        "weekly_left_m": 180.0,
        "weekly_elapsed_pct": 14.1,
        "session_pct": 42.0,
        "session_window": "5h",
        "level": "over",
        "pace_line": "weekly over even pace",
        "pid": 4242,
        "snapshot_at": "2026-12-05T20:59:00+00:00",
        "updated_at": "2026-12-05T20:59:30+00:00",
        "error": null,
        "instance": "inst-private-id",
        "token": "0123456789abcdef0123456789abcdef",
        "upstream": "https://user:p4ss@api.example.com/v1",
        "nested": {"Authorization": "Bearer x", "github_token": "y", "keep": 1},
    });
    let p = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &p,
    };
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let tok = bearer();
    let now = at(NOW);

    let dash = route_at(&get("/v1/dashboard/snapshot", &hdr), &snap, Some(&tok), now);
    assert_eq!(dash.status, 200);
    assert_eq!(dash.header("cache-control"), Some("no-store"));
    assert_eq!(dash.header("content-type"), Some("application/json"));
    assert_eq!(dash.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(dash.header("connection"), Some("close"));
    assert!(dash.header("etag").is_none());
    assert_eq!(
        dash.header("content-length"),
        Some(dash.body.len().to_string().as_str())
    );

    let st_resp = route_at(&get("/v1/status", &hdr), &snap, Some(&tok), now);
    let pace_resp = route_at(&get("/v1/pacing", &hdr), &snap, Some(&tok), now);
    let prov_resp = route_at(&get("/v1/providers", &hdr), &snap, Some(&tok), now);
    assert_eq!(
        (st_resp.status, pace_resp.status, prov_resp.status),
        (200, 200, 200)
    );

    let dash_body = body(&dash);
    let mut top_keys: Vec<&str> = dash_body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    top_keys.sort_unstable();
    assert_eq!(
        top_keys,
        [
            "captured_at",
            "environment",
            "pacing",
            "providers",
            "schema_version",
            "status"
        ]
    );
    assert_eq!(dash_body["schema_version"], SCHEMA_VERSION);
    assert_eq!(dash_body["captured_at"], now.to_rfc3339());
    assert_eq!(dash_body["environment"], ENVIRONMENT_PRODUCTION);
    assert_eq!(dash_body["status"], body(&st_resp)["status"]);
    assert_eq!(dash_body["pacing"], body(&pace_resp)["pacing"]);
    assert_eq!(dash_body["providers"], body(&prov_resp)["providers"]);

    // Secrets and daemon-private fields are stripped/redacted identically.
    let text = String::from_utf8(dash.body.clone()).unwrap();
    for forbidden in [
        "0123456789abcdef",
        "Bearer",
        "sk-ant",
        "p4ss",
        "inst-private-id",
    ] {
        assert!(!text.contains(forbidden), "leaked {forbidden}");
    }

    // HEAD returns the exact same headers and Content-Length with an empty body.
    let head_req = format!("HEAD /v1/dashboard/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
    let head_resp = route_at(head_req.as_bytes(), &snap, Some(&tok), now);
    assert_eq!(head_resp.status, 200);
    assert!(head_resp.body.is_empty());
    assert_eq!(head_resp.header("cache-control"), Some("no-store"));
    assert_eq!(
        head_resp.header("content-length"),
        dash.header("content-length")
    );

    // no-store carries no ETag and ignores If-None-Match.
    let inm_resp = route_at(
        &get(
            "/v1/dashboard/snapshot",
            &format!("{hdr}If-None-Match: *\r\n"),
        ),
        &snap,
        Some(&tok),
        now,
    );
    assert_eq!(inm_resp.status, 200);
    assert!(inm_resp.header("etag").is_none());
}
