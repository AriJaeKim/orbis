use super::*;

#[test]
fn schedules_derive_only_known_quota_resets_from_the_live_dispatch_snapshot() {
    use crate::schedules::ScheduleDispatcher;
    let now = fixed_now();
    let reset_s = now.timestamp() + 300;
    let reset_ms = DateTime::from_timestamp(reset_s, 0)
        .unwrap()
        .timestamp_millis();
    let mut status = quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 25.0, 30.0, json!({}));
    status["meters"]["claude"]["five_hour"] = json!({"pct": 100.0, "resets_at_epoch": reset_s});
    status["meters"]["codex"]["five_hour"] = Value::Null;
    status["meters"]["codex"]["weekly"] = Value::Null;
    status["meters"]["codex"]["primary"] = json!({"pct": 80.0, "resets_at_epoch": reset_s});
    status["meters"]["codex"]["limit_reached"] = json!("rate_limit_reached");
    let providers = json!({"antigravity":{"enabled":false}});
    let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(LocalThenCloudExecutor {
        local: || Ok("unused".into()),
        recorded: Mutex::new(Vec::new()),
    }))
    .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
    let quota = dispatcher.quota_windows(now.timestamp_millis());
    assert_eq!(quota.reset_by_provider_ms.get("anthropic"), Some(&reset_ms));
    assert_eq!(quota.reset_by_provider_ms.get("openai"), Some(&reset_ms));
    assert_eq!(quota.reset_by_provider_ms.get("auto"), Some(&reset_ms));
    assert!(!quota.reset_by_provider_ms.contains_key("antigravity"));
    let expired = dispatcher.quota_windows(reset_ms);
    assert!(expired.reset_by_provider_ms.is_empty());
}

#[test]
fn schedule_names_never_bypass_explicit_or_auto_pacing_holds() {
    use crate::schedules::ScheduleDispatcher;
    let exec = Arc::new(LocalThenCloudExecutor {
        local: || Ok("unused".into()),
        recorded: Mutex::new(Vec::new()),
    });
    let status = quota_status_with_meters(
        100.0,
        20.0,
        30.0,
        40.0,
        50.0,
        60.0,
        json!({"claude":"hold"}),
    );
    let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
        .with_schedule_test_memory().with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), json!({
            "claude":{"enabled":true}, "codex":{"enabled":false}, "antigravity":{"enabled":false},
        })))))
        .with_now_fn(fixed_now);
    let mut run = schedule_run_for_fallback_test();
    run.target_thread_id = None;
    for provider in ["claude", "auto"] {
        run.provider = Some(provider.into());
        // Direct runs are workers; the role comes from routing, not the name.
        for name in ["worker", "Main Orchestrator", "Neon", "Neon-worker"] {
            run.name = name.into();
            assert!(dispatcher.dispatch(&run).is_err(), "{provider}/{name}");
        }
    }
    assert!(exec.recorded.lock().unwrap().is_empty());
}

#[test]
fn scheduled_auto_skips_local_tier_and_routes_to_tool_capable_cli() {
    use crate::schedules::ScheduleDispatcher;
    // The local tier would reply successfully with an invented report; `auto` must never
    // reach it.
    let exec = Arc::new(LocalThenCloudExecutor {
        local: || Ok("Digest: all green; 3 PRs open.".into()),
        recorded: Mutex::new(Vec::new()),
    });
    let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
        .with_schedule_test_memory().with_cloud_fallback_snapshot(cloud_snapshot_for_test())
        .with_now_fn(fixed_now);
    let out = dispatcher.dispatch(&schedule_run_for_fallback_test()).unwrap();
    assert!(out.contains("cloud ran on"), "{out}");
    let seen = exec.recorded.lock().unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        SCHEDULE_TOOL_CAPABLE_PROVIDERS
            .iter()
            .any(|&kind| provider_aliases(kind).contains(&seen[0].as_str())),
        "{seen:?}"
    );
}

#[test]
fn scheduled_auto_skips_online_bonsai_and_fails_closed_without_tool_capable_cli() {
    use crate::schedules::ScheduleDispatcher;
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 25.0, 30.0, json!({}));
    let all_enabled = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "antigravity": { "enabled": true },
        "bonsai": { "enabled": true }
    });
    let only_bonsai = json!({
        "claude": { "enabled": false },
        "codex": { "enabled": false },
        "antigravity": { "enabled": false },
        "bonsai": { "enabled": true }
    });
    // Bonsai is enabled and the local tier would answer successfully, yet a scheduled
    // `auto` run still routes only to a tool-capable CLI.
    let exec = Arc::new(LocalThenCloudExecutor {
        local: || Ok("Charter Not Found / Environment Empty".into()),
        recorded: Mutex::new(Vec::new()),
    });
    let snapshot_status = status.clone();
    let mixed: Arc<ScheduleCloudSnapshot> =
        Arc::new(move || Some((snapshot_status.clone(), all_enabled.clone())));
    let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
        .with_schedule_test_memory().with_cloud_fallback_snapshot(mixed)
        .with_now_fn(fixed_now);
    dispatcher.dispatch(&schedule_run_for_fallback_test()).unwrap();
    {
        let seen = exec.recorded.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        for toolless in ["auto", "bonsai", "qwen4", "local", "colab"] {
            assert_ne!(seen[0], toolless, "{seen:?}");
        }
    }

    // Only bonsai eligible: fail closed, never touching the executor.
    let snapshot_status = status;
    let bonsai_only: Arc<ScheduleCloudSnapshot> =
        Arc::new(move || Some((snapshot_status.clone(), only_bonsai.clone())));
    let none_eligible = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
        .with_cloud_fallback_snapshot(bonsai_only)
        .with_now_fn(fixed_now);
    let err = none_eligible.dispatch(&schedule_run_for_fallback_test()).unwrap_err();
    assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
    assert_eq!(exec.recorded.lock().unwrap().len(), 1);

    // Every tool-capable CLI on pacing hold: fail closed as well.
    let held_status = quota_status_with_meters(
        10.0,
        10.0,
        20.0,
        15.0,
        25.0,
        30.0,
        json!({ "claude": "hold", "codex": "hold", "antigravity": "hold" }),
    );
    let held: Arc<ScheduleCloudSnapshot> = Arc::new(move || {
        Some((
            held_status.clone(),
            json!({ "claude": { "enabled": true }, "codex": { "enabled": true }, "antigravity": { "enabled": true }, "bonsai": { "enabled": true } }),
        ))
    });
    let all_held = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
        .with_cloud_fallback_snapshot(held)
        .with_now_fn(fixed_now);
    let err = all_held.dispatch(&schedule_run_for_fallback_test()).unwrap_err();
    assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
    assert_eq!(exec.recorded.lock().unwrap().len(), 1);

    // No live snapshot wired: fail closed.
    let plain = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>);
    let err = plain.dispatch(&schedule_run_for_fallback_test()).unwrap_err();
    assert!(err.contains(NO_TOOL_CAPABLE_PROVIDER), "{err}");
    assert_eq!(exec.recorded.lock().unwrap().len(), 1);
}

#[test]
fn scheduled_explicit_provider_pin_is_honored_without_rerouting() {
    use crate::schedules::ScheduleDispatcher;
    for pin in ["codex", "qwen4", "bonsai"] {
        let exec = Arc::new(LocalThenCloudExecutor {
            local: || Err(PromptError::Timeout("x".into())),
            recorded: Mutex::new(Vec::new()),
        });
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
            .with_schedule_test_memory().with_cloud_fallback_snapshot(cloud_snapshot_for_test())
            .with_now_fn(fixed_now);
        let mut run = schedule_run_for_fallback_test();
        run.provider = Some(pin.into());
        let out = dispatcher.dispatch(&run).unwrap();
        assert!(out.contains(&format!("cloud ran on {pin}")), "{out}");
        assert_eq!(exec.recorded.lock().unwrap().as_slice(), [pin]);
    }
}

#[test]
fn project_feed_records_turn_with_selected_model() {
    let root = temp_dir("project-feed");
    let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
    let feed = store
        .lock()
        .unwrap()
        .ensure_project_thread("demo", None)
        .unwrap();
    let exec = Arc::new(ModelRecordingExecutor {
        calls: Mutex::new(vec![]),
        missing: vec![],
    });
    let config = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(exec.clone());
    let token_value = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_value).unwrap();
    let auth = format!("Authorization: Bearer {token_value}\r\n");
    let providers = json!({"claude":{"enabled":true,"models":["claude-sonnet-4-5"]}});
    let snap = Snapshot {
        status: &quota_status_with_meters(10., 10., 20., 20., 30., 30., json!({})).into(),
        providers: &providers,
    };
    let payload = json!({"prompt":"ping","thread_id":feed.id,"record_in_thread":true,
            "provider":"claude","model":"claude-sonnet-4-5","effort":"high"});
    let raw = http_post("/v1/prompt", payload.to_string().as_bytes(), &auth);
    let result = route_with_web_host(&raw, &snap, &config, Some(&token), fixed_now());
    assert_eq!(result.status, 200, "{:?}", result.body);
    assert_eq!(
        exec.calls.lock().unwrap().as_slice(),
        &[("claude".into(), Some("claude-sonnet-4-5".into()))]
    );
    assert_eq!(
        store
            .lock()
            .unwrap()
            .get_thread(&feed.id)
            .unwrap()
            .messages
            .len(),
        2
    );

    let path = root.join("projects.json");
    std::fs::write(&path, br#"[{"id":"demo","target":{"provider":"claude","model":"claude-sonnet-4-5","effort":"high"}}]"#).unwrap();
    let turn = json!({"prompt":"continue","thread_id":feed.id,"record_in_thread":true});
    let request = http_post("/v1/prompt", turn.to_string().as_bytes(), &auth);
    let result = route_with_web_host(&request, &snap, &config, Some(&token), fixed_now());
    assert_eq!(result.status, 200, "{:?}", result.body);
    assert_eq!(exec.calls.lock().unwrap().last().unwrap().1.as_deref(), Some("claude-sonnet-4-5"));
    std::fs::write(&path, br#"[{"id":"demo","providers":["codex"]}]"#).unwrap();
    let blocked = Snapshot { status: &json!({}).into(), providers: &json!({"codex":{"enabled":false}}) };
    let result = route_with_web_host(&raw, &blocked, &config, Some(&token), fixed_now());
    assert_eq!(result.status, 503);
    assert_eq!(exec.calls.lock().unwrap().len(), 2);
    std::fs::write(&path, br#"[{"id":"demo","providers":["claude"]}]"#).unwrap();
    let mut conflicting = payload.clone();
    conflicting["provider"] = json!("codex");
    let other = http_post("/v1/prompt", conflicting.to_string().as_bytes(), &auth);
    let result = route_with_web_host(&other, &snap, &config, Some(&token), fixed_now());
    assert_eq!(result.status, 200, "{:?}", result.body);
    assert_eq!(exec.calls.lock().unwrap().last().unwrap().0, "claude");
    std::fs::write(&path, br#"[{"id":"demo","target":null}]"#).unwrap();
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
    let auto = Snapshot { status: &status.into(), providers: &providers };
    let mut auto_request = payload;
    auto_request["provider"] = json!("auto");
    let auto_raw = http_post("/v1/prompt", auto_request.to_string().as_bytes(), &auth);
    let result = route_with_web_host(&auto_raw, &auto, &config, Some(&token), fixed_now());
    assert_eq!(result.status, 200, "{:?}", result.body);
    assert_ne!(exec.calls.lock().unwrap().last().unwrap().0, "codex");
}

#[test]
fn scheduled_pins_enforce_admission_and_canonical_project_assignment() {
    let root = temp_dir("scheduled-pins");
    let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
    let feed = store.lock().unwrap().ensure_project_thread("demo", None).unwrap();
    let exec = Arc::new(ModelRecordingExecutor { calls: Mutex::new(vec![]), missing: vec![] });
    let config = WebHostConfig::new().with_prompt_threads(store).with_prompt_executor(exec.clone()).for_schedule();
    let providers = json!({"codex":{"enabled":true},"gemini":{"enabled":true},"bonsai":{"enabled":true}});
    let run = |provider: &str, model: &str, status: Value| {
        let payload = json!({"prompt":"ping","thread_id":feed.id,"record_in_thread":true,
            "provider":provider,"model":model});
        let raw = http_post("/v1/prompt", payload.to_string().as_bytes(), "");
        route_with_web_host(&raw, &Snapshot { status: &status.into(), providers: &providers }, &config, None, fixed_now())
    };
    for result in [
        run("Codex", "", json!({"provider_pacing_modes":{"codex":"hold"}})),
        run("CoDeX", "", quota_status_with_meters(1., 1., 100., 1., 1., 1., json!({}))),
        run("Bonsai", "qwen4-35b", json!({"provider_pacing_modes":{"qwen4":"hold"}})),
    ] {
        assert_eq!(result.status, 503, "{:?}", parse_json_body(&result));
        assert_eq!(parse_json_body(&result)["error"]["code"], "scheduled_thread_provider_unavailable");
    }
    std::fs::write(root.join("projects.json"), br#"[{"id":"demo","providers":["gemini"]}]"#).unwrap();
    let healthy = quota_status_with_meters(1., 1., 1., 1., 1., 1., json!({}));
    let denied = run("codex", "", healthy.clone());
    assert_eq!(denied.status, 503);
    assert_eq!(parse_json_body(&denied)["error"]["code"], "project_provider_unavailable");
    assert!(exec.calls.lock().unwrap().is_empty());
    let allowed = run("AGY", "", healthy);
    assert_eq!(allowed.status, 200, "{:?}", parse_json_body(&allowed));
    assert_eq!(exec.calls.lock().unwrap()[0].0, "gemini");
}

#[test]
fn project_with_multiple_providers_honors_permitted_request_and_rejects_unassigned() {
    let root = temp_dir("project-multi");
    let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
    let feed = store.lock().unwrap().ensure_project_thread("demo", None).unwrap();
    let exec = Arc::new(ModelRecordingExecutor { calls: Mutex::new(vec![]), missing: vec![] });
    let config = WebHostConfig::new()
        .with_prompt_threads(store)
        .with_prompt_executor(exec.clone());
    let token_value = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_value).unwrap();
    let auth = format!("Authorization: Bearer {token_value}\r\n");
    let providers = json!({
        "claude":{"enabled":true},"codex":{"enabled":true},"gemini":{"enabled":true}
    });
    let snap = Snapshot { status: &json!({}).into(), providers: &providers };
    std::fs::write(root.join("projects.json"), br#"[{"id":"demo","providers":["claude","codex"]}]"#).unwrap();
    let run = |provider: &str| {
        let payload = json!({"prompt":"ping","thread_id":feed.id,"record_in_thread":true,"provider":provider});
        let raw = http_post("/v1/prompt", payload.to_string().as_bytes(), &auth);
        let result = route_with_web_host(&raw, &snap, &config, Some(&token), fixed_now());
        assert_eq!(result.status, 200, "{:?}", result.body);
        exec.calls.lock().unwrap().last().unwrap().0.clone()
    };
    assert_eq!(run("codex"), "codex");
    assert_eq!(run("gemini"), "claude");
    assert_eq!(run("claude"), "claude");
    // An Auto project honors an explicit eligible provider instead of forcing "auto".
    std::fs::write(root.join("projects.json"), br#"[{"id":"demo","target":null}]"#).unwrap();
    assert_eq!(run("codex"), "codex");
}

#[test]
fn whitespace_padded_project_cannot_bypass_assigned_providers() {
    let root = temp_dir("project-padded");
    let store = Arc::new(Mutex::new(ThreadStore::open(&root).unwrap()));
    let exec = Arc::new(ModelRecordingExecutor { calls: Mutex::new(vec![]), missing: vec![] });
    let config = WebHostConfig::new()
        .with_prompt_threads(store)
        .with_prompt_executor(exec.clone());
    let token_value = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(token_value).unwrap();
    let auth = format!("Authorization: Bearer {token_value}\r\n");
    let providers = json!({"claude":{"enabled":true},"codex":{"enabled":true},"gemini":{"enabled":true}});
    let snap = Snapshot { status: &json!({}).into(), providers: &providers };
    std::fs::write(root.join("projects.json"), br#"[{"id":"demo","providers":["claude"]}]"#).unwrap();
    for project in ["demo", " demo ", "\tdemo\n"] {
        let payload = json!({"prompt":"ping","project":project,"provider":"gemini"});
        let raw = http_post("/v1/prompt", payload.to_string().as_bytes(), &auth);
        let result = route_with_web_host(&raw, &snap, &config, Some(&token), fixed_now());
        assert_eq!(result.status, 200, "{project:?}: {:?}", result.body);
        let call = exec.calls.lock().unwrap().last().unwrap().clone();
        assert_eq!(call.0, "claude", "{project:?} bypassed the assignment");
    }
    assert_eq!(exec.calls.lock().unwrap().len(), 3);
}

#[test]
fn scheduled_auto_never_passes_local_model_and_skips_missing_cli() {
    use crate::schedules::ScheduleDispatcher;
    let exec = Arc::new(ModelRecordingExecutor {
        calls: Mutex::new(Vec::new()),
        missing: vec!["claude"],
    });
    let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::clone(&exec) as Arc<dyn PromptExecutor>)
        .with_schedule_test_memory().with_cloud_fallback_snapshot(cloud_snapshot_for_test())
        .with_now_fn(fixed_now);
    let mut run = schedule_run_for_fallback_test();
    run.model = Some("qwen3-coder-30b".into());
    let out = dispatcher.dispatch(&run).unwrap();
    assert!(out.contains("cloud ran on"), "{out}");
    let calls = exec.calls.lock().unwrap();
    assert!(calls.len() >= 2, "{calls:?}");
    for (provider, model) in calls.iter() {
        assert_ne!(provider, "auto");
        assert!(
            model.as_deref().is_none_or(|m| !m.contains("qwen") && !m.contains("bonsai")),
            "{provider}: {model:?}"
        );
    }
    assert_ne!(calls.last().unwrap().0, "claude", "missing CLI must be skipped: {calls:?}");
}

#[test]
fn post_api_prompt_ignores_display_label_resolved_model_in_auto() {
    // Mobile Auto composer sends the routed model's display label; it must not be
    // dispatched as a model id (the CLI model check would reject it as invalid_request).
    for label in ["Claude Sonnet 5.5", "Bonsai 2.5 27B (Local)"] {
        assert!(validate_model(label).is_err(), "{label}");
        let exec = Arc::new(ModelRecordingExecutor {
            calls: Mutex::new(Vec::new()),
            missing: Vec::new(),
        });
        let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
        let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
        let providers = json!({
            "claude": { "enabled": true },
            "codex": { "enabled": true },
            "antigravity": { "enabled": true },
            "bonsai": { "enabled": false }
        });
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers,
        };
        let payload = serde_json::to_vec(&json!({
            "prompt": "Mobilize all work",
            "provider": "auto",
            "model": "",
            "resolved_model": label,
            "mode": "power"
        }))
        .unwrap();
        let resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
        let body = parse_json_body(&resp);
        assert_ne!(body["error"]["code"], "invalid_request", "{label}: {body}");
        assert_ne!(body["error"]["code"], "invalid_model", "{label}: {body}");
        let calls = exec.calls.lock().unwrap();
        assert!(!calls.is_empty(), "{label}");
        for (provider, model) in calls.iter() {
            assert!(
                model.as_deref().is_none_or(|m| validate_model(m).is_ok()),
                "{label}: {provider} got {model:?}"
            );
        }
    }
}

#[test]
fn post_api_prompt_auto_falls_back_to_loopback_on_cloud_timeout() {
    assert_auto_retries_cloud_cli(|| Err(PromptError::Timeout("cli_timeout".into())));
}

#[test]
fn post_api_prompt_auto_falls_back_to_loopback_on_empty_cloud_reply() {
    assert_auto_retries_cloud_cli(|| {
        extract_cli_stream_reply(concat!(
            "{\"event\":\"init\"}\n",
            "{\"event\":\"step_update\",\"state\":\"DONE\",\"step_type\":\"agent_response\"}\n",
            "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\" \"}}\n"
        ))
    });
    assert_auto_retries_cloud_cli(|| {
        parse_agy_json_reply(r#"{"result":{"status":"SUCCESS","response":""}}"#)
    });
    assert_auto_retries_cloud_cli(|| Ok(" ".to_owned()));
}

#[test]
fn post_api_prompt_auto_falls_back_to_loopback_on_transient_cloud_cli_failure() {
    // A cloud CLI that crashes (e.g. mid auto-update), loses its pipes, or reports an error
    // status must not surface `prompt_backend_error` in Auto when the local tier can answer.
    assert_auto_retries_cloud_cli(|| Err(PromptError::Backend("cli_failed_exit_1".into())));
    assert_auto_retries_cloud_cli(|| {
        Err(PromptError::Backend("cli_failed: update in progress".into()))
    });
    assert_auto_retries_cloud_cli(|| Err(PromptError::Backend("cli_wait_failed".into())));
    assert_auto_retries_cloud_cli(|| Err(PromptError::Backend("cli_status_error".into())));
    assert_auto_retries_cloud_cli(|| parse_agy_json_reply("not json"));
}

#[test]
fn backend_failure_classification_is_fixed_and_bounds_loopback_retry() {
    let cases = [
        ("cli_empty_output", "empty_reply", true),
        ("agy_empty_reply", "empty_reply", true),
        ("cli_failed_exit_2", "cli_failed", true),
        ("cli_failed: secret stderr", "cli_failed", true),
        ("cli_stdout_read_failed", "cli_io_error", true),
        ("cli_result_error", "cli_error", true),
        ("cli_status_failed", "cli_error", true),
        ("agy_bad_json", "agy_error", true),
        ("agy_status_error", "agy_error", true),
        ("cli_output_too_large", "output_too_large", false),
        ("loopback_backend_error", "local_model_error", false),
        ("invalid harness response: eof", "harness_bad_response", false),
        ("missing content in harness response", "harness_bad_response", false),
        ("something else entirely", "unknown", false),
    ];
    for (raw, reason, retry) in cases {
        let failure = BackendFailure::classify(raw);
        assert_eq!(failure.reason(), reason, "{raw}");
        assert!(!failure.message().is_empty(), "{raw}");
        assert_eq!(failure.permits_cloud_to_loopback_retry(), retry, "{raw}");
        let err = PromptError::Backend(raw.to_owned());
        assert_eq!(err.permits_loopback_retry(true, true), retry, "{raw}");
        // A local primary never retries the local tier on a backend error.
        assert!(!err.permits_loopback_retry(false, true), "{raw}");
    }
}

#[test]
fn failed_cli_result_with_nonempty_text_keeps_retryable_category() {
    let frame = "{\"type\":\"result\",\"is_error\":true,\"result\":\"model overloaded SENTINEL_STDERR\"}\n";
    let err = extract_cli_stream_reply(frame).unwrap_err();
    let PromptError::Backend(raw) = &err else { panic!("{err:?}") };
    assert_eq!(BackendFailure::classify(raw), BackendFailure::CliError);
    assert!(err.permits_loopback_retry(true, true));
    assert_auto_retries_cloud_cli(|| {
        extract_cli_stream_reply("{\"type\":\"result\",\"is_error\":true,\"result\":\"model overloaded SENTINEL_STDERR\"}
")
    });
}

#[test]
fn retry_trace_detail_never_contains_raw_stderr() {
    let err = PromptError::Backend("cli_failed: SENTINEL_STDERR echoed prompt".into());
    let d = retry_trace_detail(&err);
    assert!(!d.contains("SENTINEL_STDERR"), "{d}");
    assert!(d.starts_with("cli_failed"), "{d}");
}

#[test]
fn post_api_prompt_backend_error_reports_sanitized_reason_without_leaking_stderr() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let executor = Arc::new(FailingPromptExecutor {
        error: PromptError::Backend("cli_failed: token=sk-live-SECRET path /home/example (exit 1, authentication)".into()),
        calls: Mutex::new(0),
    });
    let cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
    let payload = serde_json::to_vec(&json!({
        "prompt": "Summarize status",
        "provider": "claude",
        "model": "claude-sonnet-4-5"
    }))
    .unwrap();
    let resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 502);
    assert_eq!(*executor.calls.lock().unwrap(), 1, "pinned provider runs exactly once");
    let body = parse_json_body(&resp);
    assert_eq!(body["error"]["code"], "prompt_backend_error");
    assert_eq!(body["error"]["reason"], "cli_failed");
    assert_eq!(body["error"]["detail"], "authentication");
    assert_eq!(body["error"]["message"], BackendFailure::CliFailed.message());
    let raw_body = String::from_utf8(resp.body).unwrap();
    assert!(!raw_body.contains("SECRET"), "{raw_body}");
    assert!(!raw_body.contains("example"), "{raw_body}");
    assert!(!raw_body.contains("Summarize"), "{raw_body}");
}

fn assert_auto_retries_cloud_cli(primary: fn() -> Result<String, PromptError>) {
    struct TestCloudCli(fn() -> Result<String, PromptError>);

    impl CliPromptRunner for TestCloudCli {
        fn run_prompt(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            assert_eq!(request.provider, "gemini");
            assert_eq!(request.model.as_deref(), Some(AGY_DEFAULT_MODEL));
            (self.0)().map(|reply| PromptExecutionOutput {
                reply,
                provider: request.provider.clone(),
                model: AGY_DEFAULT_MODEL.to_owned(),
                latency_ms: None,
            })
        }

        fn run_prompt_with_trace(
            &self,
            request: &ResolvedPromptRequest,
            trace_store: Option<&PromptTraceStore>,
        ) -> Result<PromptExecutionOutput, PromptError> {
            let result = self.run_prompt(request);
            let store = trace_store.unwrap();
            let pid = request.prompt_id.as_deref().unwrap();
            let event = match &result {
                Ok(out) => PromptTraceEvent::new("done", "Done", &out.reply, "ok", 0),
                Err(err) => PromptTraceEvent::new("error", "Error", &err.to_string(), "error", 0),
            };
            store.push_event(pid, event);
            assert!(!store.snapshot(pid, None).done);
            result
        }
    }

    const LOCAL_URL: &str = "http://127.0.0.1:8096";
    const PROMPT_ID: &str = "auto-cloud-fallback";
    let runner = NativeHarnessRunner::new(
        MockHarnessTransport::ok("local reply", DEFAULT_QWEN4_LOCAL_MODEL),
        Arc::new(crate::native_harness::MapSecretProvider::new()),
    );
    let executor = HarnessPromptExecutor::loopback_only(
        vec![LoopbackPromptEndpoint::new("qwen4", LOCAL_URL, DEFAULT_QWEN4_LOCAL_MODEL)],
        Arc::new(runner),
    )
    .with_cli_runner(Arc::new(TestCloudCli(primary)))
    .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
        StubHealthProbe { healthy_urls: [LOCAL_URL.to_owned()].into_iter().collect() },
    ))));
    let cfg = WebHostConfig::new().with_prompt_executor(Arc::new(executor));
    let snap = Snapshot { status: &Value::Null.into(), providers: &Value::Null };
    let payload = serde_json::to_vec(&json!({
        "prompt": "Generate the sound of a cat meowing",
        "provider": "auto",
        "model": AGY_DEFAULT_MODEL,
        "prompt_id": PROMPT_ID,
    }))
    .unwrap();
    let resp = route_with_web_host(&http_post("/v1/prompt", &payload, ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["provider"], "qwen4");
    assert_eq!(body["model"], DEFAULT_QWEN4_LOCAL_MODEL);
    assert_eq!(body["reply"], "local reply");
    assert_eq!(body["auto_classification"]["routed_tier"], "local");
    let trace = cfg.prompt_trace_store.snapshot(PROMPT_ID, None);
    assert!(trace.done);
    assert!(trace.events.iter().any(|event| event.title == "Retrying via loopback"));
    assert_eq!(trace.events.iter().filter(|event| matches!(event.kind.as_str(), "done" | "error")).count(), 1);
    assert_eq!(trace.events.last().unwrap().detail, "local reply");
}

#[test]
fn schedule_dispatcher_direct_auto_preserves_supported_effort_on_first_attempt() {
    use crate::schedules::ScheduleDispatcher;
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let (status, _) = cloud_snapshot_for_test()().unwrap();
    let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
        .with_schedule_test_memory()
        .with_now_fn(fixed_now)
        .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), json!({
            "codex":{"models":["gpt-6.2-sol"]},
            "claude":{"enabled":false}, "antigravity":{"enabled":false}
        })))));
    let mut run = schedule_run_for_fallback_test();
    run.reasoning_effort = Some("high".into());
    dispatcher.dispatch(&run).unwrap();
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(calls[0].effort.as_deref(), Some("high"));
}

#[test]
fn schedule_admission_checks_mixed_case_pin_against_canonical_profile() {
    let (status, mut providers) = cloud_snapshot_for_test()().unwrap();
    providers["antigravity"] = json!({"enabled":true, "models":["Gemini-Helium"]});
    let mut policy = AutoRoutePolicy::default();
    let admit = |policy: &AutoRoutePolicy| schedule_runner::admission::admit_pin(
        &Snapshot { status: &status.clone().into(), providers: &providers },
        "agy", Some("Gemini-Helium"), Some("high"), policy, None, false,
        Default::default(), false, None, fixed_now(),
    );
    assert!(admit(&policy).is_ok());
    policy.capability_scores.insert(("antigravity".into(), "gemini-helium".into()), 0.1);
    assert_eq!(admit(&policy).unwrap_err(), "scheduled_model_unavailable");
}
