use super::*;

#[test]
fn single_slot_local_and_colab_fail_fast_auto_skip_status_and_raii_release() {
    use std::net::TcpListener;
    use std::sync::mpsc;

    // Spawn a mock loopback server that signals when a request arrives and blocks until released.
    let spawn_gated_server = |reply_text: &'static str, status_line: &'static str| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            let body = if status_line.starts_with("200") {
                serde_json::to_string(&json!({
                    "model": "test-model",
                    "choices": [{"message": {"role": "assistant", "content": reply_text}}]
                }))
                .unwrap()
            } else {
                r#"{"error":"boom"}"#.to_owned()
            };
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        });
        (format!("http://127.0.0.1:{port}"), entered_rx, release_tx, handle)
    };

    let spawn_quick_server = |reply_text: &'static str, count: usize| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for _ in 0..count {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = serde_json::to_string(&json!({
                    "model": "test-model",
                    "choices": [{"message": {"role": "assistant", "content": reply_text}}]
                }))
                .unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    };

    let (local_gated_url, local_entered, local_release, local_gated_handle) =
        spawn_gated_server("local ok", "200 OK");
    let (colab_gated_url, colab_entered, colab_release, colab_gated_handle) =
        spawn_gated_server("colab ok", "200 OK");

    let cloud_providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "gemini": { "enabled": true },
        "antigravity": { "enabled": false },
        "bonsai": { "enabled": false }
    });
    let cloud_status = quota_status_with_meters(
        10.0,
        10.0,
        20.0,
        15.0,
        25.0,
        30.0,
        json!({ "claude": "hold" }),
    );
    let tracker = Arc::new(LocalConcurrencyTracker::default());
    let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
        StubHealthProbe {
            healthy_urls: vec![local_gated_url.clone(), colab_gated_url.clone()],
        },
    )));
    let exec = Arc::new(
        HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new(
                    "qwen4",
                    local_gated_url,
                    DEFAULT_QWEN4_LOCAL_MODEL,
                ),
                LoopbackPromptEndpoint::new(
                    "colab",
                    colab_gated_url,
                    DEFAULT_QWEN4_COLAB_T4_MODEL,
                ),
            ],
            Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
        )
        .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud fallback reply")))
        .with_health_probe(probe)
        .with_colab_checker(Arc::new(StubColabChecker(true)))
        .with_local_concurrency(Arc::clone(&tracker)),
    );
    let cfg = WebHostConfig::new().with_prompt_executor(exec);

    // 1. Start Request 1 on explicit "local" so it occupies the 1-task Local slot.
    let cfg_t1 = cfg.clone();
    let status_t1 = cloud_status.clone();
    let providers_t1 = cloud_providers.clone();
    let t1 = thread::spawn(move || {
        let snap = Snapshot {
            status: &status_t1.clone().into(),
            providers: &providers_t1,
        };
        let body = serde_json::to_vec(&json!({"prompt": "first local", "provider": "local"})).unwrap();
        route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg_t1, None, fixed_now())
    });
    local_entered.recv_timeout(Duration::from_secs(3)).expect("t1 should enter local server");

    let cloud_snap = Snapshot {
        status: &cloud_status.clone().into(),
        providers: &cloud_providers,
    };

    // 2. While Local slot is held, `/v1/status` reports `local_in_flight: 1, colab_in_flight: 0, max_concurrent: 1`.
    let status_busy = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(status_busy.status, 200);
    let status_json = parse_json_body(&status_busy);
    assert_eq!(status_json["provider_slots"]["local_in_flight"], 1);
    assert_eq!(status_json["provider_slots"]["colab_in_flight"], 0);
    assert_eq!(status_json["provider_slots"]["max_concurrent"], 1);

    // 3. Second concurrent explicit "local" request fails fast with 429 provider_busy + Retry-After.
    let local_body = serde_json::to_vec(&json!({"prompt": "second local", "provider": "local"})).unwrap();
    let r_local_busy = route_with_web_host(&http_post("/v1/prompt", &local_body, ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(r_local_busy.status, 429);
    assert_eq!(
        r_local_busy.header("Retry-After"),
        Some(PROVIDER_BUSY_RETRY_AFTER_SECS.to_string().as_str())
    );
    let j_local_busy = parse_json_body(&r_local_busy);
    assert_eq!(j_local_busy["error"]["code"], PROVIDER_BUSY_ERROR_CODE);
    assert!(
        j_local_busy["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("busy") && m.contains("Auto"))
    );

    // 4. Concurrent "auto" request while Local is busy skips Local and routes to Colab (t2 holds Colab slot).
    let cfg_t2 = cfg.clone();
    let status_t2 = cloud_status;
    let providers_t2 = cloud_providers.clone();
    let t2 = thread::spawn(move || {
        let snap = Snapshot {
            status: &status_t2.clone().into(),
            providers: &providers_t2,
        };
        let body = serde_json::to_vec(&json!({"prompt": "Summarize this note", "provider": "auto"})).unwrap();
        route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg_t2, None, fixed_now())
    });
    colab_entered.recv_timeout(Duration::from_secs(3)).expect("t2 should skip busy local and enter colab");

    // 5. While BOTH Local and Colab hold their 1-task slots:
    //    - `/v1/status` reports `local_in_flight: 1, colab_in_flight: 1`.
    let status_both = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(status_both.status, 200);
    let status_both_json = parse_json_body(&status_both);
    assert_eq!(status_both_json["provider_slots"]["local_in_flight"], 1);
    assert_eq!(status_both_json["provider_slots"]["colab_in_flight"], 1);

    //    - Concurrent explicit "colab" fails fast with 429 provider_busy + Retry-After.
    let colab_body = serde_json::to_vec(&json!({"prompt": "Summarize another note", "provider": "colab"})).unwrap();
    let r_colab_busy = route_with_web_host(&http_post("/v1/prompt", &colab_body, ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(r_colab_busy.status, 429);
    assert_eq!(
        r_colab_busy.header("Retry-After"),
        Some(PROVIDER_BUSY_RETRY_AFTER_SECS.to_string().as_str())
    );
    assert_eq!(parse_json_body(&r_colab_busy)["error"]["code"], PROVIDER_BUSY_ERROR_CODE);

    //    - Concurrent "auto" skips both busy Local and busy Colab and falls through to Cloud CLI.
    let auto_body = serde_json::to_vec(&json!({"prompt": "auto to cloud", "provider": "auto"})).unwrap();
    let r_auto_cloud = route_with_web_host(&http_post("/v1/prompt", &auto_body, ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(r_auto_cloud.status, 200);
    assert_eq!(parse_json_body(&r_auto_cloud)["reply"], "cloud fallback reply");

    // 6. Release both gated requests -> RAII drops release both slots automatically.
    local_release.send(()).unwrap();
    colab_release.send(()).unwrap();
    let r_t1 = t1.join().unwrap();
    let r_t2 = t2.join().unwrap();
    assert_eq!(r_t1.status, 200);
    assert_eq!(parse_json_body(&r_t1)["provider"], "qwen4");
    assert_eq!(r_t2.status, 200);
    assert_eq!(parse_json_body(&r_t2)["provider"], "colab");
    local_gated_handle.join().unwrap();
    colab_gated_handle.join().unwrap();

    let status_idle = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
    let status_idle_json = parse_json_body(&status_idle);
    assert_eq!(status_idle_json["provider_slots"]["local_in_flight"], 0);
    assert_eq!(status_idle_json["provider_slots"]["colab_in_flight"], 0);

    // 7. Error release: when a Colab request hits HTTP 500, RAII still releases the slot so the next request succeeds.
    let (err_url, err_entered, err_release, err_handle) =
        spawn_gated_server("unused", "500 Internal Server Error");
    err_release.send(()).unwrap();
    let (ok_url, ok_handle) = spawn_quick_server("recovered ok", 1);
    let err_tracker = Arc::new(LocalConcurrencyTracker::default());
    let err_exec = Arc::new(
        HarnessPromptExecutor::loopback_only(
            vec![LoopbackPromptEndpoint::new("colab", err_url, DEFAULT_QWEN4_COLAB_T4_MODEL)],
            Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
        )
        .with_local_concurrency(Arc::clone(&err_tracker)),
    );
    let err_cfg = WebHostConfig::new().with_prompt_executor(err_exec);
    let r_err = route_with_web_host(&http_post("/v1/prompt", &colab_body, ""), &cloud_snap, &err_cfg, None, fixed_now());
    let _ = err_entered.recv_timeout(Duration::from_secs(3));
    err_handle.join().unwrap();
    assert_eq!(r_err.status, 502);
    assert_eq!(err_tracker.colab_in_flight_count(), 0);

    // Next request on the same shared tracker acquires the released slot cleanly.
    let ok_exec = Arc::new(
        HarnessPromptExecutor::loopback_only(
            vec![LoopbackPromptEndpoint::new("colab", ok_url, DEFAULT_QWEN4_COLAB_T4_MODEL)],
            Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
        )
        .with_local_concurrency(Arc::clone(&err_tracker)),
    );
    let ok_cfg = WebHostConfig::new().with_prompt_executor(ok_exec);
    let r_ok = route_with_web_host(&http_post("/v1/prompt", &colab_body, ""), &cloud_snap, &ok_cfg, None, fixed_now());
    ok_handle.join().unwrap();
    assert_eq!(r_ok.status, 200);
    assert_eq!(parse_json_body(&r_ok)["reply"], "recovered ok");
    assert_eq!(err_tracker.colab_in_flight_count(), 0);
}

#[test]
fn scheduled_run_shares_single_slot_with_prompt_and_status() {
    use crate::schedules::{DueScheduleRun, ScheduleDispatcher};
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let server_handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = entered_tx.send(());
        let _ = release_rx.recv();
        let body = serde_json::to_string(&json!({
            "model": "test-model",
            "choices": [{"message": {"role": "assistant", "content": "scheduled local ok"}}]
        }))
        .unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
    });
    let local_url = format!("http://127.0.0.1:{port}");

    let svc = Arc::new(HarnessService::from_config(
        crate::harness_api::HarnessConfig {
            enabled: true,
            ..crate::harness_api::HarnessConfig::default()
        },
    ));
    let shared_tracker = Arc::new(LocalConcurrencyTracker::default());
    let endpoints = vec![LoopbackPromptEndpoint::new(
        "qwen4",
        local_url.clone(),
        DEFAULT_QWEN4_LOCAL_MODEL,
    )];
    let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
        StubHealthProbe {
            healthy_urls: vec![local_url],
        },
    )));
    let shared_exec = Arc::new(
        HarnessPromptExecutor::from_service(Arc::clone(&svc))
            .with_fw_dir(std::env::temp_dir())
            .with_local_concurrency(Arc::clone(&shared_tracker))
            .with_loopback_endpoints(endpoints.clone())
            .with_health_probe(probe)
            .with_colab_checker(Arc::new(StubColabChecker(false)))
            .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud fallback reply"))),
    );
    let dispatcher = PromptExecutorScheduleDispatcher::for_harness(
        Arc::clone(&svc),
        std::env::temp_dir(),
    )
    .with_local_concurrency(Arc::clone(&shared_tracker))
    .with_schedule_test_memory().with_cloud_fallback_snapshot(cloud_snapshot_for_test())
    .with_loopback_endpoints(endpoints);

    let cfg = WebHostConfig::new().with_prompt_executor(shared_exec);
    let cloud_providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "gemini": { "enabled": true },
        "antigravity": { "enabled": false },
        "bonsai": { "enabled": false }
    });
    let cloud_status = quota_status_with_meters(
        10.0,
        10.0,
        20.0,
        15.0,
        25.0,
        30.0,
        json!({ "claude": "hold" }),
    );
    let cloud_snap = Snapshot {
        status: &cloud_status.into(),
        providers: &cloud_providers,
    };

    let due_run = DueScheduleRun {
        routing: Default::default(),
        core_id: None,
        category: crate::schedules::ScheduleCategory::Custom,
        schedule_id: "sched-local-slot".into(),
        name: "local-autopilot".into(),
        prompt: "Run scheduled local turn".into(),
        legacy_target: false, execution_mode: crate::schedules::ExecutionMode::Direct,
        use_schedule_provider: false,
        target_thread_id: None,
        provider: Some("local".into()),
        model: None,
        compute: None,
        reasoning_effort: None,
        scheduled_for_ms: 1_000,
        run_number: 1,
        occurrence_id: "occ:sched-local-slot:1".into(),
    };
    let sched_thread = thread::spawn(move || dispatcher.dispatch(&due_run));
    entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("scheduled run should acquire local slot and reach server");

    // While scheduled run holds the 1-task local slot, `/v1/status` reflects it.
    let status_busy = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(status_busy.status, 200);
    let status_json = parse_json_body(&status_busy);
    assert_eq!(status_json["provider_slots"]["local_in_flight"], 1);
    assert_eq!(status_json["provider_slots"]["colab_in_flight"], 0);

    // Concurrent explicit `/v1/prompt` on local is blocked with 429 provider_busy.
    let local_body = serde_json::to_vec(&json!({"prompt": "concurrent local", "provider": "local"})).unwrap();
    let r_local_busy = route_with_web_host(&http_post("/v1/prompt", &local_body, ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(r_local_busy.status, 429);
    assert_eq!(parse_json_body(&r_local_busy)["error"]["code"], PROVIDER_BUSY_ERROR_CODE);

    // Concurrent `/v1/prompt` on "auto" skips busy local and falls back to cloud.
    let auto_body = serde_json::to_vec(&json!({"prompt": "concurrent auto", "provider": "auto"})).unwrap();
    let r_auto = route_with_web_host(&http_post("/v1/prompt", &auto_body, ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(r_auto.status, 200);
    assert_eq!(parse_json_body(&r_auto)["reply"], "cloud fallback reply");

    release_tx.send(()).unwrap();
    let sched_outcome = sched_thread.join().unwrap().unwrap();
    assert!(sched_outcome.contains("scheduled local ok"));
    server_handle.join().unwrap();

    let status_idle = route_with_web_host(&http_get("/v1/status", ""), &cloud_snap, &cfg, None, fixed_now());
    assert_eq!(parse_json_body(&status_idle)["provider_slots"]["local_in_flight"], 0);
}

#[test]
fn auto_mode_local_model_hint_falls_back_when_local_slot_busy() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    let spawn_gated_server = |reply_text: &'static str| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
            let body = serde_json::to_string(&json!({
                "model": "test-model",
                "choices": [{"message": {"role": "assistant", "content": reply_text}}]
            }))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        });
        (format!("http://127.0.0.1:{port}"), entered_rx, release_tx, handle)
    };

    let (local_url, local_entered, local_release, local_handle) = spawn_gated_server("local ok");
    let (colab_url, colab_entered, colab_release, colab_handle) = spawn_gated_server("colab ok");

    let cloud_providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "gemini": { "enabled": true },
        "antigravity": { "enabled": false },
        "bonsai": { "enabled": false }
    });
    let cloud_status = quota_status_with_meters(
        10.0,
        10.0,
        20.0,
        15.0,
        25.0,
        30.0,
        json!({ "claude": "hold" }),
    );
    let tracker = Arc::new(LocalConcurrencyTracker::default());
    let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
        StubHealthProbe {
            healthy_urls: vec![local_url.clone(), colab_url.clone()],
        },
    )));
    let exec = Arc::new(
        HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new(
                    "qwen4",
                    local_url,
                    DEFAULT_QWEN4_LOCAL_MODEL,
                ),
                LoopbackPromptEndpoint::new(
                    "colab",
                    colab_url,
                    DEFAULT_QWEN4_COLAB_T4_MODEL,
                ),
            ],
            Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
        )
        .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud fallback reply")))
        .with_health_probe(probe)
        .with_colab_checker(Arc::new(StubColabChecker(true)))
        .with_local_concurrency(Arc::clone(&tracker)),
    );
    let cfg = WebHostConfig::new().with_prompt_executor(exec);

    // 1. Occupy the local `qwen4` slot.
    let cfg_t1 = cfg.clone();
    let status_t1 = cloud_status.clone();
    let providers_t1 = cloud_providers.clone();
    let t1 = thread::spawn(move || {
        let snap = Snapshot {
            status: &status_t1.clone().into(),
            providers: &providers_t1,
        };
        let body = serde_json::to_vec(&json!({"prompt": "occupy local", "provider": "qwen4"})).unwrap();
        route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg_t1, None, fixed_now())
    });
    local_entered
        .recv_timeout(Duration::from_secs(3))
        .expect("t1 should hold local slot");

    // 2. Send `provider: "auto"` with the local Qwen4 model hint
    //    (which `infer_provider_from_model` rewrites to `"qwen4"`). Because `qwen4` is busy,
    //    it retries via loopback and routes to free `colab` instead of returning 429.
    let cfg_t2 = cfg.clone();
    let status_t2 = cloud_status.clone();
    let providers_t2 = cloud_providers.clone();
    let t2 = thread::spawn(move || {
        let snap = Snapshot {
            status: &status_t2.clone().into(),
            providers: &providers_t2,
        };
        let body = serde_json::to_vec(&json!({
            "prompt": "Summarize the meeting notes",
            "provider": "auto",
            "model": DEFAULT_QWEN4_LOCAL_MODEL
        }))
        .unwrap();
        route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg_t2, None, fixed_now())
    });
    colab_entered
        .recv_timeout(Duration::from_secs(3))
        .expect("t2 should fall back from busy qwen4 hint to free colab");

    // 3. While BOTH local and Colab are occupied, `provider: "auto"` (and omitted provider)
    //    with the same local model hint falls through to Cloud instead of 429 provider_busy.
    let cloud_snap = Snapshot {
        status: &cloud_status.into(),
        providers: &cloud_providers,
    };
    let auto_hint_body = serde_json::to_vec(&json!({
        "prompt": "auto with local hint to cloud",
        "provider": "auto",
        "model": DEFAULT_QWEN4_LOCAL_MODEL
    }))
    .unwrap();
    let r_auto_cloud = route_with_web_host(
        &http_post("/v1/prompt", &auto_hint_body, ""),
        &cloud_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(r_auto_cloud.status, 200);
    assert_eq!(parse_json_body(&r_auto_cloud)["reply"], "cloud fallback reply");

    let omitted_hint_body = serde_json::to_vec(&json!({
        "prompt": "omitted provider with local hint to cloud",
        "model": DEFAULT_QWEN4_LOCAL_MODEL
    }))
    .unwrap();
    let r_omitted_cloud = route_with_web_host(
        &http_post("/v1/prompt", &omitted_hint_body, ""),
        &cloud_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(r_omitted_cloud.status, 200);
    assert_eq!(parse_json_body(&r_omitted_cloud)["reply"], "cloud fallback reply");

    local_release.send(()).unwrap();
    colab_release.send(()).unwrap();
    assert_eq!(t1.join().unwrap().status, 200);
    let r_t2 = t2.join().unwrap();
    assert_eq!(r_t2.status, 200);
    assert_eq!(parse_json_body(&r_t2)["provider"], "colab");
    local_handle.join().unwrap();
    colab_handle.join().unwrap();
}

#[test]
fn auto_mode_skips_health_and_colab_checks_when_slot_busy_in_memory() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct CountingHealthProbe {
        calls: Arc<AtomicUsize>,
    }
    impl crate::auto_router::LoopbackHealthProbe for CountingHealthProbe {
        fn is_healthy(&self, _base_url: &str, _timeout: Duration) -> bool {
            self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            true
        }
    }

    struct CountingColabChecker {
        calls: Arc<AtomicUsize>,
    }
    impl ColabAvailabilityChecker for CountingColabChecker {
        fn is_colab_available(&self) -> bool {
            self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            true
        }
    }

    let probe_calls = Arc::new(AtomicUsize::new(0));
    let colab_calls = Arc::new(AtomicUsize::new(0));
    let tracker = Arc::new(LocalConcurrencyTracker::default());
    let local_url = "http://127.0.0.1:18096".to_owned();
    let colab_url = "http://127.0.0.1:18098".to_owned();

    // Hold both slots in-memory before invoking `"auto"` routing.
    let _local_permit = tracker.try_acquire(&local_url).expect("acquire local");
    let _colab_permit = tracker.try_acquire_colab().expect("acquire colab");

    let exec = HarnessPromptExecutor::loopback_only(
        vec![
            LoopbackPromptEndpoint::new("qwen4", local_url, DEFAULT_QWEN4_LOCAL_MODEL),
            LoopbackPromptEndpoint::new("colab", colab_url, DEFAULT_QWEN4_COLAB_T4_MODEL),
        ],
        Arc::new(default_loopback_prompt_runner(Duration::from_secs(2))),
    )
    .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
        CountingHealthProbe {
            calls: Arc::clone(&probe_calls),
        },
    ))))
    .with_colab_checker(Arc::new(CountingColabChecker {
        calls: Arc::clone(&colab_calls),
    }))
    .with_local_concurrency(Arc::clone(&tracker));

    let req = ResolvedPromptRequest {
        prompt: "hello".into(),
        provider: "auto".into(),
        model: None,
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let err = exec.execute(&req).expect_err("both slots busy");
    assert!(matches!(err, PromptError::Busy(_)));
    assert_eq!(probe_calls.load(AtomicOrdering::SeqCst), 0);
    assert_eq!(colab_calls.load(AtomicOrdering::SeqCst), 0);
}
