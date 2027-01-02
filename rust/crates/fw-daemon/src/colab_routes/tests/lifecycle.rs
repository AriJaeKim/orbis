use super::*;

#[test]
fn status_returns_live_fields() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let mock = MockColabController::new(ColabStatus {
        fleet: None,
        status: ColabRuntimeState::Running,
        gpu_tier: Some(GpuTier::A100),
        model: Some("deepseek-r1".into()),
        settled_cu: Some(18.25),
        daily_settled_cu: None,
        cap_cu: Some(100.0),
        daily_cu_cap: Some(40.0),
        idle_timeout_s: Some(3600),
        always_active: true,
        lock_held: false,
        per_runtime_cu_cap: None,
        last_error: None,
    });
    let ctrl: Arc<dyn ColabController> = mock;
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");
    let resp = route_with_colab(
        &req_bytes("GET", COLAB_STATUS_PATH, Some(&auth), ""),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    let body = parse_body(&resp);
    assert_eq!(body["schema_version"], SCHEMA_VERSION);
    assert_eq!(body["status"], "running");
    assert_eq!(body["gpu_tier"], "a100");
    assert_eq!(body["model"], "deepseek-r1");
    assert_eq!(body["settled_cu"], 18.25);
    assert_eq!(body["cap_cu"], 100.0);
    assert_eq!(body["daily_cu_cap"], 40.0);
    assert_eq!(body["idle_timeout_s"], 3600);
    assert_eq!(body["always_active"], true);
}

#[test]
fn status_without_controller_returns_unknown_and_never_coerces_cu_to_zero() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");
    let resp = route_with_colab(
        &req_bytes("GET", COLAB_STATUS_PATH, Some(&auth), ""),
        &snap,
        None,
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    let body = parse_body(&resp);
    assert_eq!(body["status"], "unknown");
    assert!(body["gpu_tier"].is_null());
    assert!(body["model"].is_null());
    assert!(
        body["settled_cu"].is_null(),
        "unknown settled_cu must be null, never 0"
    );
    assert!(
        body["cap_cu"].is_null(),
        "unknown cap_cu must be null, never 0"
    );
    assert!(
        body["daily_cu_cap"].is_null(),
        "unknown daily_cu_cap must be null, never 0"
    );
    assert!(body["idle_timeout_s"].is_null());
    assert_eq!(body["always_active"], false);
}

#[test]
fn status_sanitizes_non_finite_and_negative_cu_to_null_not_zero() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let mock = MockColabController::new(ColabStatus {
        fleet: None,
        status: ColabRuntimeState::Unknown,
        gpu_tier: None,
        model: None,
        settled_cu: Some(f64::NAN),
        daily_settled_cu: None,
        cap_cu: Some(-10.0),
        daily_cu_cap: Some(0.0),
        idle_timeout_s: None,
        always_active: false,
        lock_held: false,
        per_runtime_cu_cap: None,
        last_error: None,
    });
    let ctrl: Arc<dyn ColabController> = mock;
    let resp = route_with_colab(
        &req_bytes("GET", COLAB_STATUS_PATH, None, ""),
        &snap,
        Some(&ctrl),
        None,
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    let body = parse_body(&resp);
    assert_eq!(body["status"], "unknown");
    assert!(body["settled_cu"].is_null());
    assert!(body["cap_cu"].is_null());
    assert!(body["daily_cu_cap"].is_null());
}

#[test]
fn start_validates_optional_tier_and_project_and_starts_runtime() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let mock = MockColabController::stopped_with_headroom();
    let ctrl: Arc<dyn ColabController> = mock.clone();
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");

    // Empty body works (optional payload).
    let resp_empty = route_with_colab(
        &req_bytes("POST", COLAB_START_PATH, Some(&auth), ""),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_empty.status, 200);
    assert_eq!(parse_body(&resp_empty)["status"], "starting");
    assert_eq!(
        *mock.last_start_req.lock().unwrap(),
        Some(ColabStartRequest::default())
    );

    // Explicit tier and project.
    let resp_full = route_with_colab(
        &req_bytes(
            "POST",
            COLAB_START_PATH,
            Some(&auth),
            r#"{"tier":"l4","project":"fleet-watch/colab-1"}"#,
        ),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_full.status, 200);
    let body = parse_body(&resp_full);
    assert_eq!(body["status"], "starting");
    assert_eq!(body["gpu_tier"], "l4");
    assert_eq!(
        *mock.last_start_req.lock().unwrap(),
        Some(ColabStartRequest {
            tier: Some(GpuTier::L4),
            project: Some("fleet-watch/colab-1".into()),
        })
    );
    assert_eq!(mock.start_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn start_rejects_invalid_tier_project_and_unknown_fields() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let mock = MockColabController::stopped_with_headroom();
    let ctrl: Arc<dyn ColabController> = mock.clone();
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");

    for (payload, expected_code) in [
        (r#"{"tier":"v100"}"#, "invalid_request"),
        (r#"{"tier":"t4","extra":true}"#, "invalid_request"),
        (r#"{"project":""}"#, "invalid_project"),
        (r#"{"project":"../etc/passwd"}"#, "invalid_project"),
        (r#"{"project":"/abs/path"}"#, "invalid_project"),
        (r#"{"project":"bad space"}"#, "invalid_project"),
        (r#"not-json"#, "invalid_json"),
    ] {
        let resp = route_with_colab(
            &req_bytes("POST", COLAB_START_PATH, Some(&auth), payload),
            &snap,
            Some(&ctrl),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 400, "payload={payload}");
        assert_eq!(parse_body(&resp)["error"]["code"], expected_code);
    }
    assert_eq!(mock.start_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn start_fails_closed_when_cu_cap_reached_or_unknown_or_controller_unavailable() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");

    // 1. Controller unavailable.
    let dir = crate::storage::tests::TempDir::new("no-colab-controller");
    let resp_unavail = crate::http::route_with_toggles(
        &req_bytes("POST", COLAB_START_PATH, Some(&auth), r#"{"tier":"t4"}"#),
        &snap,
        Some(&crate::toggles::ToggleStore::new(dir.path())),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_unavail.status, 503);
    assert_eq!(
        parse_body(&resp_unavail)["error"]["code"],
        "colab_controller_unavailable"
    );

    // 2. Settled CU at cap (50.0 >= 50.0).
    let at_cap = MockColabController::new(ColabStatus {
        fleet: None,
        status: ColabRuntimeState::Stopped,
        gpu_tier: Some(GpuTier::T4),
        model: None,
        settled_cu: Some(50.0),
        daily_settled_cu: None,
        cap_cu: Some(50.0),
        daily_cu_cap: Some(25.0),
        idle_timeout_s: None,
        always_active: false,
        lock_held: false,
        per_runtime_cu_cap: None,
        last_error: None,
    });
    let ctrl_cap: Arc<dyn ColabController> = at_cap.clone();
    let resp_cap = route_with_colab(
        &req_bytes("POST", COLAB_START_PATH, Some(&auth), r#"{"tier":"t4"}"#),
        &snap,
        Some(&ctrl_cap),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_cap.status, 409);
    let body_cap = parse_body(&resp_cap);
    assert_eq!(body_cap["error"]["code"], "cu_cap_reached");
    assert_eq!(body_cap["error"]["settled_cu"], 50.0);
    assert_eq!(body_cap["error"]["cap_cu"], 50.0);
    assert_eq!(at_cap.start_calls.load(Ordering::SeqCst), 0);

    // 3. Settled CU unknown (None) -> must NOT coerce to 0, must fail closed.
    let unknown_cu = MockColabController::new(ColabStatus {
        fleet: None,
        status: ColabRuntimeState::Stopped,
        gpu_tier: Some(GpuTier::T4),
        model: None,
        settled_cu: None,
        daily_settled_cu: None,
        cap_cu: Some(50.0),
        daily_cu_cap: Some(25.0),
        idle_timeout_s: None,
        always_active: false,
        lock_held: false,
        per_runtime_cu_cap: None,
        last_error: None,
    });
    let ctrl_unk: Arc<dyn ColabController> = unknown_cu.clone();
    let resp_unk = route_with_colab(
        &req_bytes("POST", COLAB_START_PATH, Some(&auth), r#"{"tier":"t4"}"#),
        &snap,
        Some(&ctrl_unk),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_unk.status, 503);
    assert_eq!(parse_body(&resp_unk)["error"]["code"], "cu_budget_unknown");
    assert_eq!(unknown_cu.start_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn stop_triggers_shutdown_and_fails_closed_when_unavailable_or_body_present() {
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");

    // Controller unavailable.
    let resp_unavail = route_with_colab(
        &req_bytes("POST", COLAB_STOP_PATH, Some(&auth), ""),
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

    let mock = MockColabController::new(ColabStatus {
        fleet: None,
        status: ColabRuntimeState::Running,
        gpu_tier: Some(GpuTier::A100),
        model: Some("qwen3".into()),
        settled_cu: Some(20.0),
        daily_settled_cu: None,
        cap_cu: Some(50.0),
        daily_cu_cap: Some(25.0),
        idle_timeout_s: Some(900),
        always_active: false,
        lock_held: false,
        per_runtime_cu_cap: None,
        last_error: None,
    });
    let ctrl: Arc<dyn ColabController> = mock.clone();

    // Unexpected body rejected.
    let resp_bad = route_with_colab(
        &req_bytes("POST", COLAB_STOP_PATH, Some(&auth), r#"{"force":true}"#),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_bad.status, 400);
    assert_eq!(parse_body(&resp_bad)["error"]["code"], "unexpected_body");
    assert_eq!(mock.stop_calls.load(Ordering::SeqCst), 0);

    // Clean stop succeeds.
    let resp_ok = route_with_colab(
        &req_bytes("POST", COLAB_STOP_PATH, Some(&auth), ""),
        &snap,
        Some(&ctrl),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_ok.status, 200);
    assert_eq!(parse_body(&resp_ok)["status"], "stopped");
    assert_eq!(mock.stop_calls.load(Ordering::SeqCst), 1);
}
