use super::*;

#[test]
fn patch_settings_toggles_always_active_fail_closed() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let mock = MockColabController::stopped_with_headroom();
    let ctrl: Arc<dyn ColabController> = mock;
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");

    // Toggle true.
    let resp_on = route_with_colab(
        &req_bytes(
            "PATCH",
            COLAB_SETTINGS_PATH,
            Some(&auth),
            r#"{"always_active":true}"#,
        ),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_on.status, 200);
    assert_eq!(parse_body(&resp_on)["always_active"], true);

    // Toggle false.
    let resp_off = route_with_colab(
        &req_bytes(
            "PATCH",
            COLAB_SETTINGS_PATH,
            Some(&auth),
            r#"{"always_active":false}"#,
        ),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_off.status, 200);
    assert_eq!(parse_body(&resp_off)["always_active"], false);

    // Fail-closed on empty, non-bool, unknown field, and unavailable controller.
    for (body, expected_code) in [
        ("", "empty_body"),
        ("{}", "invalid_request"),
        (r#"{"always_active":"true"}"#, "invalid_request"),
        (r#"{"always_active":true,"extra":1}"#, "invalid_request"),
    ] {
        let resp = route_with_colab(
            &req_bytes("PATCH", COLAB_SETTINGS_PATH, Some(&auth), body),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 400, "body={body}");
        assert_eq!(parse_body(&resp)["error"]["code"], expected_code);
    }

    let resp_unavail = route_with_colab(
        &req_bytes(
            "PATCH",
            COLAB_SETTINGS_PATH,
            Some(&auth),
            r#"{"always_active":true}"#,
        ),
        &snap,
        None,
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_unavail.status, 503);
    assert_eq!(
        parse_body(&resp_unavail)["error"]["code"],
        "colab_controller_unavailable"
    );
}

#[test]
fn patch_settings_validates_and_updates_daily_cu_cap() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let mock = MockColabController::stopped_with_headroom();
    let ctrl: Arc<dyn ColabController> = mock;
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");

    // Valid daily_cu_cap update alone.
    let resp_cap = route_with_colab(
        &req_bytes(
            "PATCH",
            COLAB_SETTINGS_PATH,
            Some(&auth),
            r#"{"daily_cu_cap":75.5}"#,
        ),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_cap.status, 200);
    let body = parse_body(&resp_cap);
    assert_eq!(body["daily_cu_cap"], 75.5);
    assert_eq!(body["always_active"], false);

    // Combined update with always_active + daily_cu_cap.
    let resp_both = route_with_colab(
        &req_bytes(
            "PATCH",
            COLAB_SETTINGS_PATH,
            Some(&auth),
            r#"{"always_active":true,"daily_cu_cap":120.0}"#,
        ),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_both.status, 200);
    let body_both = parse_body(&resp_both);
    assert_eq!(body_both["always_active"], true);
    assert_eq!(body_both["daily_cu_cap"], 120.0);

    // Verify GET /v1/colab/status reflects updated daily_cu_cap.
    let resp_status = route_with_colab(
        &req_bytes("GET", COLAB_STATUS_PATH, Some(&auth), ""),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_status.status, 200);
    assert_eq!(parse_body(&resp_status)["daily_cu_cap"], 120.0);

    assert!(parse_body(&resp_status).get("endpoint_health").is_none());
    let probe = route_with_colab(
        &req_bytes("GET", COLAB_PROBE_PATH, Some(&auth), ""),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(probe.status, 200);
    let runtime = parse_body(&probe);
    assert_eq!(runtime["endpoint_health"], "unknown");
    assert_eq!(
        runtime["endpoint_url"],
        crate::native_harness::DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL
    );

    // Reject <= 0 and non-numeric JSON values fail-closed.
    for (payload, expected_code) in [
        (r#"{"per_runtime_cu_cap":0}"#, "invalid_per_runtime_cu_cap"),
        (r#"{"per_runtime_cu_cap":3001}"#, "invalid_per_runtime_cu_cap"),
        (r#"{"daily_cu_cap":0}"#, "invalid_daily_cu_cap"),
        (r#"{"daily_cu_cap":0.0}"#, "invalid_daily_cu_cap"),
        (r#"{"daily_cu_cap":-5.0}"#, "invalid_daily_cu_cap"),
        (r#"{"daily_cu_cap":"NaN"}"#, "invalid_request"),
        (r#"{"daily_cu_cap":NaN}"#, "invalid_json"),
    ] {
        let resp = route_with_colab(
            &req_bytes("PATCH", COLAB_SETTINGS_PATH, Some(&auth), payload),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 400, "payload={payload}");
        assert_eq!(parse_body(&resp)["error"]["code"], expected_code);
    }

    // Direct validator rejects NaN, +/-Inf, 0.0, and negative f64 values.
    for bad in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        -0.001,
        -42.0,
    ] {
        assert!(!validate_daily_cu_cap(bad), "expected reject for {bad}");
        assert_eq!(
            validate_settings_request(&ColabSettingsRequest {
                per_runtime_cu_cap: None,
                max_concurrent_runtimes: None,
                always_active: None,
                daily_cu_cap: Some(bad),
            }),
            Err("invalid_daily_cu_cap")
        );
    }
    assert!(validate_daily_cu_cap(0.5));
    assert!(validate_daily_cu_cap(250.0));
}

#[test]
fn auth_and_method_checks_fail_closed() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let mock = MockColabController::stopped_with_headroom();
    let ctrl: Arc<dyn ColabController> = mock;
    let tok = test_token();
    let good_auth = format!("Bearer {TEST_TOKEN}");
    let bad_auth = "Bearer ffffffffffffffffffffffffffffffff";

    // Missing or wrong bearer token -> 401 across all 4 routes.
    for (method, path, body) in [
        ("GET", COLAB_STATUS_PATH, ""),
        ("GET", COLAB_PROBE_PATH, ""),
        ("POST", COLAB_START_PATH, ""),
        ("POST", COLAB_STOP_PATH, ""),
        ("PATCH", COLAB_SETTINGS_PATH, r#"{"always_active":true}"#),
    ] {
        for auth in [None, Some(bad_auth)] {
            let resp = route_with_colab(
                &req_bytes(method, path, auth, body),
                &snap,
                Some(&ctrl),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 401, "{method} {path}");
            assert_eq!(header_value(&resp, "WWW-Authenticate"), Some("Bearer"));
        }
    }

    // Mutating routes fail closed with 401 even when no global token is configured.
    for (method, path, body) in [
        ("POST", COLAB_START_PATH, ""),
        ("POST", COLAB_STOP_PATH, ""),
        ("PATCH", COLAB_SETTINGS_PATH, r#"{"always_active":true}"#),
    ] {
        let resp = route_with_colab(
            &req_bytes(method, path, None, body),
            &snap,
            Some(&ctrl),
            None,
            Utc::now(),
        );
        assert_eq!(resp.status, 401, "no-token {method} {path}");
    }

    // Wrong methods -> 405 with exact Allow header.
    for (method, path, expected_allow) in [
        ("POST", COLAB_STATUS_PATH, "GET, HEAD"),
        ("POST", COLAB_PROBE_PATH, "GET, HEAD"),
        ("GET", COLAB_START_PATH, "POST"),
        ("DELETE", COLAB_STOP_PATH, "POST"),
        ("POST", COLAB_SETTINGS_PATH, "PATCH"),
        ("PUT", COLAB_SETTINGS_PATH, "PATCH"),
    ] {
        let resp = route_with_colab(
            &req_bytes(method, path, Some(&good_auth), ""),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 405, "{method} {path}");
        assert_eq!(header_value(&resp, "Allow"), Some(expected_allow));
    }
}

#[test]
fn loopback_server_serves_patch_and_post_colab_routes_over_tcp() {
    let tok = test_token();
    let mock = MockColabController::stopped_with_headroom();
    let ctrl: Arc<dyn ColabController> = mock;
    let server = LoopbackServer::bind(0, Some(tok))
        .expect("bind loopback")
        .with_colab_controller(ctrl);
    let addr = server.local_addr().expect("local addr");
    let auth = format!("Bearer {TEST_TOKEN}");

    let send_over_tcp = |raw: Vec<u8>| -> String {
        let handle = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).expect("connect");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("timeout");
            stream.write_all(&raw).expect("write");
            stream.flush().expect("flush");
            let mut buf = String::new();
            stream.read_to_string(&mut buf).expect("read");
            buf
        });
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s.into(),
            providers: &p,
        };
        let mut served = false;
        for _ in 0..200 {
            if server.serve_one(&snap).expect("serve_one") {
                served = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(served, "server did not accept connection");
        handle.join().expect("client join")
    };

    let patch_raw = send_over_tcp(req_bytes(
        "PATCH",
        COLAB_SETTINGS_PATH,
        Some(&auth),
        r#"{"always_active":true}"#,
    ));
    assert!(patch_raw.starts_with("HTTP/1.1 200 OK\r\n"), "{patch_raw}");
    assert!(patch_raw.contains("\"always_active\":true"), "{patch_raw}");

    let start_raw = send_over_tcp(req_bytes(
        "POST",
        COLAB_START_PATH,
        Some(&auth),
        r#"{"tier":"a100","project":"demo"}"#,
    ));
    assert!(start_raw.starts_with("HTTP/1.1 200 OK\r\n"), "{start_raw}");
    assert!(start_raw.contains("\"gpu_tier\":\"a100\""), "{start_raw}");
    assert!(start_raw.contains("\"status\":\"starting\""), "{start_raw}");
}

#[test]
fn gpu_tier_g4_and_h100_serde_and_start_requests_work() {
    for (tier, expected_str) in [
        (GpuTier::T4, "t4"),
        (GpuTier::L4, "l4"),
        (GpuTier::A100, "a100"),
        (GpuTier::G4, "g4"),
        (GpuTier::H100, "h100"),
    ] {
        assert_eq!(tier.as_str(), expected_str);
        let encoded = serde_json::to_string(&tier).expect("serialize GpuTier");
        assert_eq!(encoded, format!("\"{expected_str}\""));
        let decoded: GpuTier = serde_json::from_str(&encoded).expect("deserialize GpuTier");
        assert_eq!(decoded, tier);
    }

    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let mock = MockColabController::stopped_with_headroom();
    let ctrl: Arc<dyn ColabController> = mock.clone();
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");

    for (tier_str, tier_enum) in [("g4", GpuTier::G4), ("h100", GpuTier::H100)] {
        let payload =
            format!(r#"{{"tier":"{tier_str}","project":"qwen4-abliterated/{tier_str}"}}"#);
        let resp = route_with_colab(
            &req_bytes("POST", COLAB_START_PATH, Some(&auth), &payload),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 200, "tier={tier_str}");
        let body = parse_body(&resp);
        assert_eq!(body["status"], "starting");
        assert_eq!(body["gpu_tier"], tier_str);
        assert_eq!(
            *mock.last_start_req.lock().unwrap(),
            Some(ColabStartRequest {
                tier: Some(tier_enum),
                project: Some(format!("qwen4-abliterated/{tier_str}")),
            })
        );
    }
    assert_eq!(mock.start_calls.load(Ordering::SeqCst), 2);
}
