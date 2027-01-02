use super::*;

#[test]
fn post_api_prompt_ad_hoc_detaches_instead_of_running_inline() {
    let (status, providers) = (
        json!({"meters": {"claude": {"weekly_pct": 40.0, "five_hour_pct": 10.0}}}),
        json!({"providers": [{"id": "claude", "enabled": true}]}),
    );
    let snap = Snapshot { status: &status.into(), providers: &providers };
    // The inline executor fails; an Ad-Hoc send must still return 202 immediately because the
    // prompt runs on a detached thread rather than through the synchronous chat path.
    let executor = Arc::new(FailingPromptExecutor {
        error: PromptError::Backend("cli_failed_exit_1".into()),
        calls: Mutex::new(0),
    });
    let cfg = WebHostConfig::new().with_prompt_executor(executor);
    let payload = serde_json::to_vec(&json!({
        "prompt": "run detached check",
        "provider": "claude",
        "model": "claude-sonnet-4-5",
        "project": "fleet-watch",
        "ad_hoc": true
    }))
    .unwrap();

    let store_dir = crate::storage::tests::temp_root("fw-prompt-adhoc");
    let store = crate::ad_hoc::AdHocStore::new(&store_dir);
    let policy = unique_temp_policy_path("detached");
    fs::write(&policy, r#"{"schema_version":1,"organization":"Org","limits":{"denied_providers":["claude"]}}"#).unwrap();
    let denied = cfg.clone().with_managed_policy_path(policy);
    let refused = respond_api_prompt_with_all_stores(
        None, &payload, &snap, Some(&denied), None, None, Some(&store), None, fixed_now(),
    );
    assert_eq!(refused.status, 403);
    assert_eq!(parse_json_body(&refused)["error"]["code"], crate::managed::DENIED);
    let resp = respond_api_prompt_with_all_stores(
        None,
        &payload,
        &snap,
        Some(&cfg),
        None,
        None,
        Some(&store),
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
    let body = parse_json_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["detached"], true);
    assert_eq!(body["ad_hoc"], true);
    assert!(body["thread_id"].as_str().is_some_and(|t| !t.is_empty()), "{body}");
    assert!(body.get("error").is_none(), "{body}");

    // Without an Ad-Hoc store the request fails closed with a specific code, never a backend error.
    let resp = respond_api_prompt_with_all_stores(
        None,
        &payload,
        &snap,
        Some(&cfg),
        None,
        None,
        None,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 503);
    assert_eq!(parse_json_body(&resp)["error"]["code"], "adhoc_unavailable");
}

#[test]
fn post_api_prompt_ad_hoc_supersedes_record_in_thread() {
    let (status, providers) = (
        json!({"meters": {"claude": {"weekly_pct": 40.0, "five_hour_pct": 10.0}}}),
        json!({"providers": [{"id": "claude", "enabled": true}]}),
    );
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let executor = Arc::new(FailingPromptExecutor {
        error: PromptError::Backend("cli_failed_exit_1".into()),
        calls: Mutex::new(0),
    });
    let cfg = WebHostConfig::new().with_prompt_executor(executor);
    let store_dir = crate::storage::tests::temp_root("fw-prompt-adhoc-record");
    let store = crate::ad_hoc::AdHocStore::new(&store_dir);
    let send = |extra: Value| {
        let mut payload = json!({
            "prompt": "run detached check",
            "provider": "claude",
            "model": "claude-sonnet-4-5",
            "thread_id": "thread-1",
            "record_in_thread": true
        });
        payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        respond_api_prompt_with_all_stores(
            None,
            &serde_json::to_vec(&payload).unwrap(),
            &snap,
            Some(&cfg),
            None,
            None,
            Some(&store),
            None,
            fixed_now(),
        )
    };

    // Ad-Hoc on: the send goes straight to a new detached thread instead of a 400.
    let resp = send(json!({"ad_hoc": true}));
    assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
    let body = parse_json_body(&resp);
    assert_eq!(body["detached"], true);
    let new_thread = body["thread_id"].as_str().unwrap_or_default();
    assert!(new_thread.starts_with("adhoc_"), "{body}");
    assert_ne!(new_thread, "thread-1");

    // Backlog saves still cannot be combined with recording into a thread.
    let resp = send(json!({"save_to_backlog": true}));
    assert_eq!(resp.status, 400);
    assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_request");
}

#[test]
fn model_drift_only_reorders_eligible_cloud_peers_at_equal_quota() {
    use crate::model_drift::{routing::LiveSnapshot, state::LoadState};
    let now = fixed_now();
    let mut rule = crate::auto_task_routing::default_rules()
        .into_iter()
        .find(|r| r.tier == TaskTier::Standard)
        .unwrap();
    let mut policy = AutoRoutePolicy::default();
    let choose = |policy: &AutoRoutePolicy, rule: &AutoRoutingRule, usage, providers: Value| {
        let status = quota_status_with_meters(
            usage, usage, 20.0, 20.0, 80.0, 80.0, json!({}),
        );
        select_task_route_from_providers(
            &Snapshot { status: &status.into(), providers: &providers }, rule, Some(policy), None, false, false, now,
        )
            .unwrap()
            .provider
    };
    // With equal headroom, Sonnet sorts before Sol by canonical model ID.
    assert_eq!(choose(&policy, &rule, 20.0, json!({})), "claude");
    policy.drift.insert(
        ("claude".into(), "claude-sonnet-5-6".into()),
        LiveSnapshot {
            state: LoadState::Throttled,
            health: None,
            canary_failed: false,
            recovery_probe_eligible: false,
        },
    );
    assert_eq!(choose(&policy, &rule, 20.0, json!({})), "codex");
    assert_eq!(choose(&policy, &rule, 19.0, json!({})), "claude");
    assert_eq!(
        choose(&policy, &rule, 20.0, json!({"codex":{"enabled":false}})),
        "claude"
    );
    rule.model = "claude-sonnet-5-5".into();
    assert_eq!(choose(&policy, &rule, 20.0, json!({})), "claude");
}

#[test]
fn task_routes_follow_the_step_down_ladder_except_for_orchestrators() {
    let now = fixed_now();
    let rule = crate::auto_task_routing::default_rules()
        .into_iter()
        .find(|r| r.tier == TaskTier::Standard)
        .unwrap();
    let mut toggles = crate::toggles::ToggleState::default();
    toggles.providers.entry("claude".into()).or_default().step_down_enabled = true;
    // Only Claude has room, and it is inside the model-downgrade band.
    let status = quota_status_with_meters(83.0, 83.0, 20.0, 20.0, 20.0, 20.0, json!({}));
    let providers = json!({"codex":{"enabled":false},"antigravity":{"enabled":false}});
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let policy = AutoRoutePolicy::default();
    let model = |toggles, orchestrator| {
        select_task_route(&snap, &rule, Some(&policy), toggles, orchestrator, now)
            .unwrap()
            .model
    };
    assert_eq!(model(None, false), "claude-sonnet-5-6");
    assert_eq!(model(Some(&toggles), false), "claude-haiku-5-5");
    assert_eq!(model(Some(&toggles), true), "claude-sonnet-5-6");
}

#[test]
fn calibration_only_changes_ties_with_fresh_comparable_evidence() {
    let dir = crate::storage::tests::temp_root("calibration-routing");
    let eval = ProviderEvalStore::new(&dir);
    let policies = AutoPolicyStore::new(&dir);
    let now = fixed_now();
    let policy = || {
        AutoRoutePolicy::from_stores(Some(&policies), Some(&eval), "implementation", &[], now)
    };
    let mut rule = crate::auto_task_routing::default_rules()
        .into_iter()
        .find(|r| r.tier == TaskTier::Standard)
        .unwrap();
    let choose = |rule: &AutoRoutingRule, claude_usage, providers: Value| {
        let status = quota_status_with_meters(
            claude_usage,
            claude_usage,
            20.0,
            20.0,
            80.0,
            80.0,
            json!({}),
        );
        select_task_route_from_providers(
            &Snapshot { status: &status.into(), providers: &providers }, rule, Some(&policy()), None, false, false, now,
        )
            .unwrap()
            .provider
    };
    assert_eq!(choose(&rule, 20.0, json!({})), "claude");
    let mut report = json!({"stall_count":0, "models":[
        {"provider":"claude","model":"claude-sonnet-5-6","samples":10,"passed":6,"tool_calling":true},
        {"provider":"codex","model":"gpt-6.2-sol","samples":10,"passed":null,"tool_calling":true}
    ]});
    crate::calibration::record(&dir, &report.to_string(), now).unwrap();
    assert_eq!(choose(&rule, 20.0, json!({})), "claude");
    report["models"][1]["passed"] = json!(9);
    crate::calibration::record(&dir, &report.to_string(), now).unwrap();
    assert_eq!(choose(&rule, 20.0, json!({})), "codex");
    assert_eq!(choose(&rule, 19.0, json!({})), "claude");
    assert_eq!(
        choose(&rule, 20.0, json!({"codex":{"enabled":false}})),
        "claude"
    );
    rule.model = "claude-sonnet-5-5".into();
    assert_eq!(choose(&rule, 20.0, json!({})), "claude");
    rule.model = "auto".into();
    let mut disabled = policies.load().unwrap();
    disabled.auto_adjust_capabilities = false;
    fs::write(
        policies.policy_path(),
        serde_json::to_vec(&disabled).unwrap(),
    )
    .unwrap();
    assert_eq!(choose(&rule, 20.0, json!({})), "claude");
}

#[test]
fn web_auto_prompt_applies_saved_tier_and_effort_but_honors_explicit_model() {
    let dir = crate::storage::tests::temp_root("prompt-task-routing");
    let store = ToggleStore::new(&dir);
    let mut rules = crate::auto_task_routing::default_rules();
    rules[0].model = "claude-haiku-5-5".into();
    rules[0].match_keywords.push("palette".into());
    store.apply_patch(&crate::toggles::TogglePatch {
        auto_routing_rules: Some(rules),
        ..Default::default()
    }, fixed_now().timestamp_millis()).unwrap();
    let executor = Arc::new(StubPromptExecutor::new("Done"));
    let mut config = WebHostConfig::new().with_prompt_executor(executor.clone());
    config.task_routing_toggles = Some(store);
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 5.0, 5.0, json!({}));
    let snap = Snapshot { status: &status.into(), providers: &json!({}) };
    for (request, model) in [
        (json!({"prompt": "Adjust the palette", "provider": "auto", "model": "auto"}), "claude-haiku-5-5"),
        (json!({"prompt": "Adjust the palette", "provider": "claude", "model": "claude-sonnet-5-5"}), "claude-sonnet-5-5"),
    ] {
        let response = respond_api_prompt(None, request.to_string().as_bytes(), &snap, Some(&config), fixed_now());
        assert_eq!(response.status, 200, "{}", parse_json_body(&response));
        assert_eq!(parse_json_body(&response)["model"], model);
    }
    let requests = executor.recorded.lock().unwrap();
    assert_eq!(requests[0].effort.as_deref(), Some("low"));
    let (_, args) = build_cli_command_spec(&requests[0]).unwrap();
    assert!(args.windows(2).any(|pair| pair == ["--effort", "low"]));
    assert_eq!(requests[1].effort, None);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn post_api_prompt_auto_high_risk_project_rules_and_corrupt_policy_escalate_to_cloud() {
    use crate::http::route_with_web_host_and_auto_stores;
    use crate::storage::tests::temp_root;

    let dir = temp_root("prompt-auto-high-risk");
    let policy_store = AutoPolicyStore::new(&dir);
    let eval_store = ProviderEvalStore::new(&dir);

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
        json!({ "codex": "hold" }),
    );
    let cloud_snap = Snapshot {
        status: &cloud_status.into(),
        providers: &cloud_providers,
    };

    // Mark both local & colab URLs as "healthy" in probe so only policy prevents routing to them.
    let local_url = "http://127.0.0.1:59101".to_owned();
    let colab_url = "http://127.0.0.1:59102".to_owned();
    let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
        StubHealthProbe {
            healthy_urls: vec![local_url.clone(), colab_url.clone()],
        },
    )));
    let cli_runner = Arc::new(MockCliPromptRunner::new("cloud escalated"));
    let mut exec = Arc::new(
        HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new(
                    "qwen4",
                    local_url,
                    DEFAULT_QWEN4_LOCAL_MODEL,
                ),
                LoopbackPromptEndpoint::new("colab", colab_url, DEFAULT_QWEN4_COLAB_T4_MODEL),
            ],
            Arc::new(default_loopback_prompt_runner(Duration::from_secs(2))),
        )
        .with_cli_runner(cli_runner.clone())
        .with_health_probe(probe)
        .with_colab_checker(Arc::new(StubColabChecker(true))),
    );
    Arc::get_mut(&mut exec).unwrap().project_rules =
        Some(crate::project_rules::Source(dir.clone(), Default::default()));
    let cfg = WebHostConfig::new().with_prompt_executor(exec);
    let rows = json!([{"id":"demo","name":"Demo",
        "rules":[{"enabled":true,"text":"Deploy to production"}]}]);
    std::fs::write(dir.join("projects.json"), rows.to_string()).unwrap();
    let prompt = br#"{"prompt":"Adjust the palette","project":"demo","provider":"auto"}"#;
    let response = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", prompt, ""), &cloud_snap, &cfg,
        Some(&policy_store), Some(&eval_store), None, fixed_now(),
    );
    assert_eq!(response.status, 200);
    let result = parse_json_body(&response);
    assert_eq!(result["auto_classification"]["requires_action_confirmation"], true);
    assert_eq!(result["auto_classification"]["routed_tier"], "cloud");
    assert_eq!(cli_runner.recorded.lock().unwrap()[0].prompt.matches("Deploy to production").count(), 1);

    // 1. High-risk prompt escalates straight to cloud even when local & Colab are healthy.
    let high_risk_body = serde_json::to_vec(&json!({
        "prompt": "Update JWT auth and rotate secret token in .env",
        "provider": "auto"
    }))
    .unwrap();
    let r_high = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", &high_risk_body, ""),
        &cloud_snap,
        &cfg,
        Some(&policy_store),
        Some(&eval_store),
        None,
        fixed_now(),
    );
    assert_eq!(r_high.status, 200);
    let j_high = parse_json_body(&r_high);
    assert_eq!(j_high["reply"], "cloud escalated");
    assert_eq!(j_high["auto_classification"]["is_high_risk"], true);
    assert_eq!(
        j_high["auto_classification"]["requires_action_confirmation"],
        true
    );
    assert_eq!(j_high["auto_classification"]["routed_tier"], "cloud");
    assert_eq!(
        j_high["auto_classification"]["category"],
        "high_risk_sensitive"
    );

    // 2. High-risk touched_paths also escalates straight to cloud.
    let path_body = serde_json::to_vec(&json!({
        "prompt": "Refactor helper function",
        "provider": "auto",
        "touched_paths": ["crates/auth/oauth_token.rs"]
    }))
    .unwrap();
    let r_path = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", &path_body, ""),
        &cloud_snap,
        &cfg,
        Some(&policy_store),
        Some(&eval_store),
        None,
        fixed_now(),
    );
    assert_eq!(r_path.status, 200);
    let j_path = parse_json_body(&r_path);
    assert_eq!(j_path["auto_classification"]["is_high_risk"], true);
    assert_eq!(
        j_path["auto_classification"]["requires_action_confirmation"],
        true
    );
    assert_eq!(j_path["auto_classification"]["routed_tier"], "cloud");

    // 3. Corrupt auto-policy.json fails safe to cloud escalation (never silently routes local).
    std::fs::write(policy_store.policy_path(), b"{corrupt json").unwrap();
    let normal_body = serde_json::to_vec(&json!({
        "prompt": "Say hello",
        "provider": "auto"
    }))
    .unwrap();
    let r_corrupt = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", &normal_body, ""),
        &cloud_snap,
        &cfg,
        Some(&policy_store),
        Some(&eval_store),
        None,
        fixed_now(),
    );
    assert_eq!(r_corrupt.status, 200);
    let j_corrupt = parse_json_body(&r_corrupt);
    assert_eq!(j_corrupt["auto_classification"]["is_high_risk"], true);
    assert_eq!(
        j_corrupt["auto_classification"]["requires_action_confirmation"],
        true
    );
    assert_eq!(j_corrupt["auto_classification"]["routed_tier"], "cloud");
    assert_eq!(
        j_corrupt["auto_classification"]["matched_rules"],
        json!(["auto_policy_unavailable"])
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn post_api_prompt_auto_respects_category_tiers_concurrency_limit_and_capability_scores() {
    use crate::auto_policy::{AutoPolicyUpdate, ResourceGuards};
    use crate::http::route_with_web_host_and_auto_stores;
    use crate::provider_eval::{RecordOutcomeRequest, TaskOutcome};
    use crate::storage::tests::temp_root;

    let dir = temp_root("prompt-auto-policy-eval");
    let policy_store = AutoPolicyStore::new(&dir);
    let eval_store = ProviderEvalStore::new(&dir);

    // Expect 1 local qwen4 request (for concurrency=2 test), 1 local bonsai request (capability preference),
    // and 3 colab requests (1 research_analysis skipping local, 1 concurrency=2 overflow, 1 low capability score).
    let (qwen_port, _, qwen_handle) = spawn_mock_openai_loopback_server(
        "local qwen4 ok",
        DEFAULT_QWEN4_LOCAL_MODEL,
        1,
    );
    let (bonsai_port, _, bonsai_handle) =
        spawn_mock_openai_loopback_server("local bonsai ok", DEFAULT_BONSAI_MODEL, 1);
    let (colab_port, _, colab_handle) =
        spawn_mock_openai_loopback_server("colab ok", DEFAULT_QWEN4_COLAB_T4_MODEL, 3);

    let qwen_url = format!("http://127.0.0.1:{qwen_port}");
    let bonsai_url = format!("http://127.0.0.1:{bonsai_port}");
    let colab_url = format!("http://127.0.0.1:{colab_port}");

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

    let tracker = Arc::new(LocalConcurrencyTracker::default());
    let probe = Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
        StubHealthProbe {
            healthy_urls: vec![qwen_url.clone(), bonsai_url.clone(), colab_url.clone()],
        },
    )));
    let exec = Arc::new(
        HarnessPromptExecutor::loopback_only(
            vec![
                LoopbackPromptEndpoint::new(
                    "qwen4",
                    qwen_url.clone(),
                    DEFAULT_QWEN4_LOCAL_MODEL,
                ),
                LoopbackPromptEndpoint::new("bonsai", bonsai_url.clone(), DEFAULT_BONSAI_MODEL),
                LoopbackPromptEndpoint::new(
                    "colab",
                    colab_url,
                    DEFAULT_QWEN4_COLAB_T4_MODEL,
                ),
            ],
            Arc::new(default_loopback_prompt_runner(Duration::from_secs(5))),
        )
        .with_cli_runner(Arc::new(MockCliPromptRunner::new("cloud fallback")))
        .with_health_probe(probe)
        .with_colab_checker(Arc::new(StubColabChecker(true)))
        .with_local_concurrency(Arc::clone(&tracker)),
    );
    let cfg = WebHostConfig::new().with_prompt_executor(exec);

    // 1. Category allowed_tiers: "research_analysis" allows ["colab", "cloud"] (skips local).
    let research_body = serde_json::to_vec(&json!({
        "prompt": "Research and compare relational database architectures",
        "provider": "auto"
    }))
    .unwrap();
    let r_research = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", &research_body, ""),
        &cloud_snap,
        &cfg,
        Some(&policy_store),
        Some(&eval_store),
        None,
        fixed_now(),
    );
    assert_eq!(r_research.status, 200);
    let j_research = parse_json_body(&r_research);
    assert_eq!(j_research["provider"], "colab");
    assert_eq!(
        j_research["auto_classification"]["category"],
        "research_analysis"
    );
    assert_eq!(j_research["auto_classification"]["routed_tier"], "colab");
    assert_eq!(j_research["auto_classification"]["is_high_risk"], false);

    // 2. Configurable max_concurrent_local_requests = 2 allows 2nd concurrent local permit
    //    and overflows the 3rd (when bonsai is also saturated).
    let base_policy = policy_store.load().unwrap();
    policy_store
        .replace(
            AutoPolicyUpdate {
                schema_version: Some(base_policy.schema_version),
                high_risk_rules: base_policy.high_risk_rules,
                categories: base_policy.categories,
                resource_guards: ResourceGuards {
                    max_concurrent_local_requests: 2,
                    ..base_policy.resource_guards
                },
                eval_on_add_provider: base_policy.eval_on_add_provider,
                auto_adjust_capabilities: base_policy.auto_adjust_capabilities,
                auto_delegate_mode: base_policy.auto_delegate_mode,
                peer_roles: base_policy.peer_roles,
                auto_route_to_backlog: base_policy.auto_route_to_backlog,
                updated_at_ms: None,
            },
            1_700_000_001_000,
        )
        .unwrap();

    let p_qwen1 = tracker.try_acquire_with_limit(&qwen_url, 2).unwrap();
    let chat_body = serde_json::to_vec(&json!({
        "prompt": "Hello there",
        "provider": "auto"
    }))
    .unwrap();
    // With 1 permit held on qwen4 and policy limit=2, qwen4 still handles the 2nd slot.
    let r_conc_ok = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", &chat_body, ""),
        &cloud_snap,
        &cfg,
        Some(&policy_store),
        Some(&eval_store),
        None,
        fixed_now(),
    );
    assert_eq!(r_conc_ok.status, 200);
    let j_conc_ok = parse_json_body(&r_conc_ok);
    assert_eq!(j_conc_ok["provider"], "qwen4");
    assert_eq!(j_conc_ok["auto_classification"]["routed_tier"], "local");

    // Saturate qwen4 (2/2) and bonsai (2/2) -> 3rd local overflows to colab.
    let p_qwen2 = tracker.try_acquire_with_limit(&qwen_url, 2).unwrap();
    let p_bon1 = tracker.try_acquire_with_limit(&bonsai_url, 2).unwrap();
    let p_bon2 = tracker.try_acquire_with_limit(&bonsai_url, 2).unwrap();
    let r_conc_overflow = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", &chat_body, ""),
        &cloud_snap,
        &cfg,
        Some(&policy_store),
        Some(&eval_store),
        None,
        fixed_now(),
    );
    assert_eq!(r_conc_overflow.status, 200);
    let j_conc_overflow = parse_json_body(&r_conc_overflow);
    assert_eq!(j_conc_overflow["provider"], "colab");
    assert_eq!(
        j_conc_overflow["auto_classification"]["routed_tier"],
        "colab"
    );
    drop((p_qwen1, p_qwen2, p_bon1, p_bon2));

    // 3. Low capability score (< MIN_AUTO_CAPABILITY_SCORE = 0.35) skips qwen4 and routes to bonsai.
    for i in 0..3 {
        eval_store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "qwen4".into(),
                    model: DEFAULT_QWEN4_LOCAL_MODEL.into(),
                    category: None,
                    outcome: TaskOutcome::Fail,
                    latency_ms: None,
                },
                1_700_000_002_000 + i,
            )
            .unwrap();
    }
    let r_cap_fallback = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", &chat_body, ""),
        &cloud_snap,
        &cfg,
        Some(&policy_store),
        Some(&eval_store),
        None,
        fixed_now(),
    );
    assert_eq!(r_cap_fallback.status, 200);
    let j_cap_fallback = parse_json_body(&r_cap_fallback);
    assert_eq!(j_cap_fallback["provider"], "bonsai");
    assert_eq!(
        j_cap_fallback["auto_classification"]["routed_tier"],
        "local"
    );

    // Also drop bonsai below 0.35 -> both local models skipped, falls through to colab.
    for i in 0..3 {
        eval_store
            .record_outcome(
                &RecordOutcomeRequest {
                    provider: "bonsai".into(),
                    model: DEFAULT_BONSAI_MODEL.into(),
                    category: None,
                    outcome: TaskOutcome::Fail,
                    latency_ms: None,
                },
                1_700_000_003_000 + i,
            )
            .unwrap();
    }
    let r_cap_colab = route_with_web_host_and_auto_stores(
        &http_post("/v1/prompt", &chat_body, ""),
        &cloud_snap,
        &cfg,
        Some(&policy_store),
        Some(&eval_store),
        None,
        fixed_now(),
    );
    assert_eq!(r_cap_colab.status, 200);
    let j_cap_colab = parse_json_body(&r_cap_colab);
    assert_eq!(j_cap_colab["provider"], "colab");
    assert_eq!(j_cap_colab["auto_classification"]["routed_tier"], "colab");

    qwen_handle.join().unwrap();
    bonsai_handle.join().unwrap();
    colab_handle.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn select_auto_provider_for_policy_respects_single_cloud_provider_category() {
    let now = fixed_now();
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 25.0, 30.0, json!({}));
    let providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "gemini": { "enabled": true },
        "antigravity": { "enabled": true },
        "bonsai": { "enabled": false }
    });

    let gemini_only = AutoRoutePolicy {
        category: "custom_gemini".into(),
        allowed_providers: vec!["gemini".into()],
        ..AutoRoutePolicy::default()
    };
    let picked = select_auto_provider_for_policy(
        &status,
        &providers,
        RiskLevel::Medium,
        Some(&gemini_only),
        now,
    )
    .expect("gemini-only category should select antigravity");
    assert_eq!(picked.provider.as_str(), "antigravity");

    // When only claude is enabled, a gemini-only category must fail closed with no_eligible_provider.
    let claude_only_providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": false },
        "gemini": { "enabled": false },
        "antigravity": { "enabled": false },
        "bonsai": { "enabled": false }
    });
    let err = select_auto_provider_for_policy(
        &status,
        &claude_only_providers,
        RiskLevel::Medium,
        Some(&gemini_only),
        now,
    )
    .unwrap_err();
    assert_eq!(err, "no_eligible_provider");
}
