use super::*;

#[test]
fn custom_core_dispatch_uses_saved_rules_and_target() {
    let root = temp_dir("custom-core");
    let spec: Value =
        serde_json::from_str(include_str!("../../../../../../docs/custom-core.schema.json")).unwrap();
    let mut core = spec["examples"][0].clone();
    core["provider"] = json!("codex");
    core["model"] = json!("gpt-example");
    core["instructions"] = json!("Explain the invariant.");
    std::fs::write(root.join("custom-cores.json"), json!([core]).to_string()).unwrap();
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
    cfg.core_dir = Some(root);
    let payload = json!({"core_id":"user-review","provider":"claude","prompt":"Review this"});
    let resp = route_with_web_host(
        &http_post("/v1/prompt", payload.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let requests = executor.recorded.lock().unwrap();
    assert_eq!(requests[0].provider, "codex");
    assert_eq!(requests[0].model.as_deref(), Some("gpt-example"));
    assert!(requests[0].prompt.contains("Explain the invariant."));
    assert!(requests[0].prompt.contains("Review this"));
    drop(requests);

    core["verification"] = json!("evidence");
    std::fs::write(cfg.core_dir.as_ref().unwrap().join("custom-cores.json"), json!([core]).to_string()).unwrap();
    let mut keyed = payload;
    keyed["client_request_id"] = json!("evidence");
    let request = http_post("/v1/prompt", keyed.to_string().as_bytes(), "");
    let send = || route_with_web_host(&request, &snap, &cfg, None, fixed_now());
    let first = send();
    assert_eq!(first.status, 422);
    assert_eq!(parse_json_body(&first)["error"]["code"], "core_evidence_missing");
    let retry = send();
    assert_eq!(retry.status, 422);
    assert_eq!(parse_json_body(&retry)["replayed"], true);
    assert_eq!(executor.recorded.lock().unwrap().len(), 2);
}

#[test]
fn post_api_prompt_keeps_codex_api_billing_explicit() {
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
    for (provider, expected) in [
        ("codex_2", "codex_api"), ("codex_api", "codex_api"),
        ("Codex API Key", "codex_api"), ("codex_api_work", "codex_api_work"),
        ("codex", "codex"),
    ] {
        let payload = json!({"provider": provider, "prompt":"test", "model":"gpt-example"});
        let resp = route_with_web_host(&http_post("/v1/prompt", payload.to_string().as_bytes(), ""),
            &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200);
        assert_eq!(parse_json_body(&resp)["provider"], expected);
        assert_eq!(executor.recorded.lock().unwrap().last().unwrap().provider, expected);
    }
}

#[test]
fn prompt_only_bills_the_selected_t3_api_instance() {
    let empty = json!({});
    let snap = Snapshot { status: &empty.clone().into(), providers: &empty };
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new().with_prompt_executor(executor);
    cfg.t3_quota = crate::t3_quota::T3QuotaConfig::from_config(&json!({
        "t3_provider_instance_ids": {"codex_api": "work-API"}
    })).unwrap();
    for (provider, expected) in [("work-API", "codex_api"), ("codex_2", "codex_2")] {
        let payload = json!({"provider":provider,"prompt":"test","model":"gpt-example"});
        let resp = route_with_web_host(&http_post("/v1/prompt", payload.to_string().as_bytes(), ""),
            &snap, &cfg, None, fixed_now());
        assert_eq!(parse_json_body(&resp)["provider"], expected);
    }
}

#[test]
fn post_api_prompt_happy_path_and_denylist_rejection() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let executor = Arc::new(StubPromptExecutor::new("hello from rust daemon"));
    let cfg = WebHostConfig::new().with_prompt_executor(executor);

    // Happy path with explicit provider and attachments.
    let payload = serde_json::to_vec(&json!({
        "prompt": "Summarize status",
        "provider": "claude",
        "model": "claude-sonnet-4-5",
        "effort": "medium",
        "project": "fleet-watch",
        "attachments": ["a.txt", {"name": "b.log"}]
    }))
    .unwrap();
    let resp = route_with_web_host(
        &http_post("/v1/prompt", &payload, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["reply"], "hello from rust daemon");
    assert_eq!(body["provider"], "claude");
    assert_eq!(body["model"], "claude-sonnet-4-5");
    assert_eq!(body["latency_ms"], 17);

    // Forbidden model `gemini-4-blocked` is rejected in every casing/prefix.
    for forbidden in [
        "gemini-4-blocked",
        "GEMINI-4-BLOCKED",
        "antigravity/gemini-4-blocked",
    ] {
        let bad = serde_json::to_vec(&json!({
            "prompt": "test",
            "provider": "antigravity",
            "model": forbidden
        }))
        .unwrap();
        let resp = route_with_web_host(
            &http_post("/v1/prompt", &bad, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 400, "model {forbidden} must be rejected");
        assert_eq!(parse_json_body(&resp)["error"]["code"], "forbidden_model");
    }

    // More than 8 attachments is rejected.
    let too_many = serde_json::to_vec(&json!({
        "prompt": "test",
        "provider": "claude",
        "attachments": ["1", "2", "3", "4", "5", "6", "7", "8", "9"]
    }))
    .unwrap();
    let resp = route_with_web_host(
        &http_post("/v1/prompt", &too_many, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 400);
    assert_eq!(
        parse_json_body(&resp)["error"]["code"],
        "too_many_attachments"
    );
}

const RATE_LIMIT_ALLOWED_LINE: &str = concat!(
    r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1790000000,"rateLimitType":"five_hour","overageStatus":"rejected"},"#,
    r#""uuid":"u-1","session_id":"s-1"}"#,
);

const RATE_LIMIT_WARNING_LINE: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1790000000,"rateLimitType":"seven_day"},"session_id":"s-1"}"#;

#[test]
fn rate_limit_event_never_leaks_into_delta_output_or_final_reply() {
    // Allowed telemetry is silently absorbed: no event at all.
    assert!(parse_cli_stream_line(RATE_LIMIT_ALLOWED_LINE).is_empty());
    // Malformed / status-less telemetry is also absorbed, never echoed.
    assert!(parse_cli_stream_line(r#"{"type":"rate_limit_event"}"#).is_empty());
    assert!(parse_cli_stream_line(r#"{"type":"rate_limit_event","rate_limit_info":{}}"#).is_empty());

    // A non-allowed status becomes one concise status line, not raw JSON output.
    let warn = parse_cli_stream_line(RATE_LIMIT_WARNING_LINE);
    assert_eq!(warn.len(), 1);
    assert_eq!(warn[0].kind, "status");
    assert_eq!(warn[0].title, "Rate limit");
    assert_eq!(warn[0].detail, "seven_day limit status: allowed_warning");
    for line in [RATE_LIMIT_ALLOWED_LINE, RATE_LIMIT_WARNING_LINE] {
        for ev in parse_cli_stream_line(line) {
            assert_ne!(ev.kind, "delta");
            assert!(!ev.detail.contains('{') && !ev.detail.contains("resetsAt"));
        }
    }

    // The final reply is built from the result, never from the telemetry line.
    let ndjson = format!(
        "{}\n{}\n{}\n{}",
        r#"{"type":"system","subtype":"init","model":"claude-sonnet-5-5"}"#,
        RATE_LIMIT_ALLOWED_LINE,
        RATE_LIMIT_WARNING_LINE,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"final reply"}"#,
    );
    assert_eq!(extract_cli_stream_reply(&ndjson).unwrap(), "final reply");
    // With no result line, telemetry alone must not become the reply.
    let only_telemetry = format!("{RATE_LIMIT_ALLOWED_LINE}\n{RATE_LIMIT_WARNING_LINE}");
    assert!(extract_cli_stream_reply(&only_telemetry).is_err());
}

#[test]
fn claude_permission_mode_allow_list_and_env_default_fail_closed() {
    use ClaudePermissionMode::{AcceptEdits, BypassPermissions, Default, DontAsk};
    for (raw, expected) in [
        ("acceptEdits", Some(AcceptEdits)),
        ("dontAsk", Some(DontAsk)),
        ("bypassPermissions", Some(BypassPermissions)),
        ("default", Some(Default)),
        (" dontAsk ", Some(DontAsk)),
    ] {
        assert_eq!(resolve_claude_permission_mode(Some(raw), None), Ok(expected), "{raw}");
    }
    for bad in ["plan", "auto", "acceptedits", "DontAsk", "--dangerously-skip-permissions", "x y"] {
        assert_eq!(resolve_claude_permission_mode(Some(bad), None), Err(()), "{bad}");
        // An explicit invalid value is rejected even when a valid daemon default exists.
        assert_eq!(resolve_claude_permission_mode(Some(bad), Some("dontAsk")), Err(()));
    }
    // Unset / blank request falls back to the daemon default; invalid default fails closed.
    assert_eq!(resolve_claude_permission_mode(None, Some("dontAsk")), Ok(Some(DontAsk)));
    assert_eq!(resolve_claude_permission_mode(Some("  "), Some("acceptEdits")), Ok(Some(AcceptEdits)));
    assert_eq!(resolve_claude_permission_mode(None, Some("bogus")), Ok(None));
    assert_eq!(resolve_claude_permission_mode(None, None), Ok(None));
    // An explicit `default` overrides a daemon default.
    assert_eq!(resolve_claude_permission_mode(Some("default"), Some("bypassPermissions")), Ok(Some(Default)));
}

#[test]
fn claude_command_spec_uses_the_lower_of_the_run_and_request_modes() {
    let mut req = ResolvedPromptRequest {
        prompt: "hi".into(),
        provider: "claude".into(),
        model: Some("claude-sonnet-5-5".into()),
        effort: None,
        project: None,
        attachments: Vec::new(),
        history: Vec::new(),
        prompt_id: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let full = HeadlessMode::resolve(None, false, None);
    let edits = HeadlessMode::resolve(None, false, Some(RuntimeMode::AutoAcceptEdits));
    let plan = HeadlessMode::resolve(None, true, None);
    for (run, mode, expected) in [
        (full, None, "bypassPermissions"),
        (full, Some(ClaudePermissionMode::BypassPermissions), "bypassPermissions"),
        (full, Some(ClaudePermissionMode::DontAsk), "dontAsk"),
        (full, Some(ClaudePermissionMode::AcceptEdits), "acceptEdits"),
        (full, Some(ClaudePermissionMode::Default), "manual"),
        // A request can never raise what the thread, schedule or policy allows.
        (edits, Some(ClaudePermissionMode::BypassPermissions), "acceptEdits"),
        (plan, None, "plan"),
        (plan, Some(ClaudePermissionMode::BypassPermissions), "plan"),
    ] {
        req.agy_mode = run;
        req.permission_mode = mode;
        for stream_json in [false, true] {
            let (_, args) = build_cli_command_spec_for_mode(&req, stream_json).unwrap();
            let at = args.iter().position(|a| a == "--permission-mode").expect("flag");
            assert_eq!(args[at + 1], expected);
            let (_, args, _) = build_cli_stdin_command_spec_for_mode(&req, stream_json).unwrap();
            let at = args.iter().position(|a| a == "--permission-mode").expect("stdin flag");
            assert_eq!(args[at + 1], expected);
        }
    }
    // Other providers never receive a Claude-only flag.
    req.provider = "codex".into();
    req.model = Some("gpt-6-luna".into());
    let (_, args) = build_cli_command_spec_for_mode(&req, true).unwrap();
    assert!(!args.iter().any(|a| a == "--permission-mode"));
}

#[test]
fn explicit_claude_mode_above_the_managed_ceiling_is_refused() {
    use ClaudePermissionMode::{AcceptEdits, BypassPermissions, Default, DontAsk};
    let edits = Some(RuntimeMode::AutoAcceptEdits);
    for (mode, ceiling, refused) in [
        (Some(BypassPermissions), None, false),
        (Some(BypassPermissions), Some(RuntimeMode::Auto), true),
        (Some(DontAsk), edits, true),
        (Some(AcceptEdits), edits, false),
        (Some(Default), Some(RuntimeMode::ApprovalRequired), false),
        (None, Some(RuntimeMode::ApprovalRequired), false),
    ] {
        assert_eq!(exceeds_managed_ceiling(mode, ceiling), refused, "{mode:?} {ceiling:?}");
    }
}

#[test]
fn post_api_prompt_enforces_managed_policy_runtime_mode_ceiling_on_permission_mode() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let policy = unique_temp_policy_path("route");
    write_ceiling_policy(&policy, "approval-required");
    let cfg = WebHostConfig::new()
        .with_managed_policy_path(policy.clone())
        .with_prompt_executor(executor.clone());
    let post = |mode: Option<&str>| {
        let mut body = json!({
            "prompt": "test", "provider": "claude", "model": "claude-sonnet-5-5"
        });
        if let Some(mode) = mode {
            body["permission_mode"] = json!(mode);
        }
        let body = serde_json::to_vec(&body).unwrap();
        route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg, None, fixed_now())
    };

    for mode in ["bypassPermissions", "dontAsk", "acceptEdits"] {
        let resp = post(Some(mode));
        assert_eq!(resp.status, 403, "{mode}");
        assert_eq!(parse_json_body(&resp)["error"]["code"], "runtime_mode_ceiling", "{mode}");
    }
    // Refused requests never reach the executor.
    assert!(executor.recorded.lock().unwrap().is_empty());

    // The CLI default stays allowed under the tightest ceiling.
    for mode in [None, Some("default")] {
        assert_eq!(post(mode).status, 200);
        let req = executor.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.permission_mode, mode.map(|_| ClaudePermissionMode::Default));
        assert_eq!(req.agy_mode.access, PermissionMode::Supervised);
    }

    // A mode at the ceiling is allowed.
    write_ceiling_policy(&policy, "auto-accept-edits");
    assert_eq!(post(Some("acceptEdits")).status, 200);
    assert_eq!(
        executor.recorded.lock().unwrap().last().unwrap().permission_mode,
        Some(ClaudePermissionMode::AcceptEdits)
    );
    assert_eq!(post(Some("bypassPermissions")).status, 403);

    // An unreadable policy fails closed with 503 and never reaches the executor.
    let before = executor.recorded.lock().unwrap().len();
    fs::write(&policy, "{bad policy").unwrap();
    let resp = post(Some("acceptEdits"));
    assert_eq!(resp.status, 503);
    assert_eq!(parse_json_body(&resp)["error"]["code"], "managed_policy_unavailable");
    assert_eq!(post(None).status, 503);
    fs::write(&policy, r#"{"schema_version":1,"organization":"Org","limits":{"denied_providers":["anthropic"]}}"#).unwrap();
    assert_eq!(post(None).status, 403);
    assert_eq!(executor.recorded.lock().unwrap().len(), before);
}

#[test]
fn post_api_prompt_ignores_permission_mode_for_non_claude_providers_under_ceiling() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let policy = unique_temp_policy_path("non-claude");
    write_ceiling_policy(&policy, "approval-required");
    let cfg = WebHostConfig::new()
        .with_managed_policy_path(policy)
        .with_prompt_executor(executor.clone());
    let send = |body: serde_json::Value| {
        let body = serde_json::to_vec(&body).unwrap();
        route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg, None, fixed_now())
    };
    let resp = send(json!({
        "prompt": "test", "provider": "codex", "permission_mode": "bypassPermissions"
    }));
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    // The Claude mode cannot lift the managed limit on Codex.
    assert_eq!(
        executor.recorded.lock().unwrap().last().unwrap().agy_mode.access,
        PermissionMode::Supervised
    );

    // The same mode on Claude is still refused, and an invalid string still fails with 400.
    let resp = send(json!({
        "prompt": "test", "provider": "claude", "permission_mode": "bypassPermissions"
    }));
    assert_eq!(resp.status, 403);
    let resp = send(json!({
        "prompt": "test", "provider": "codex", "permission_mode": "bogus"
    }));
    assert_eq!(resp.status, 400);
    assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_permission_mode");
}

#[test]
fn post_api_prompt_validates_permission_mode_before_ad_hoc_and_backlog_branches() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_managed_policy_path(unique_temp_policy_path("adhoc"))
        .with_prompt_executor(executor.clone());
    let post = |extra: Value| {
        let mut body = json!({ "prompt": "test", "provider": "claude" });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        let body = serde_json::to_vec(&body).unwrap();
        route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg, None, fixed_now())
    };
    for flag in ["ad_hoc", "save_to_backlog"] {
        let resp = post(json!({ flag: true, "permission_mode": "plan" }));
        assert_eq!(resp.status, 400, "{flag}");
        assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_permission_mode", "{flag}");
    }
    for mode in ["default", "bypassPermissions"] {
        let resp = post(json!({ "ad_hoc": true, "permission_mode": mode }));
        assert_eq!(resp.status, 400, "{mode}");
        assert_eq!(
            parse_json_body(&resp)["error"]["code"],
            "permission_mode_unsupported_for_ad_hoc",
            "{mode}"
        );
    }
    assert!(executor.recorded.lock().unwrap().is_empty());
}

#[test]
fn post_api_prompt_validates_and_forwards_permission_mode() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_managed_policy_path(unique_temp_policy_path("none"))
        .with_prompt_executor(executor.clone());
    let post = |mode: Value| {
        let body = serde_json::to_vec(&json!({
            "prompt": "test", "provider": "claude", "model": "claude-sonnet-5-5",
            "permission_mode": mode
        })).unwrap();
        route_with_web_host(&http_post("/v1/prompt", &body, ""), &snap, &cfg, None, fixed_now())
    };

    for (raw, expected) in [
        ("acceptEdits", Some(ClaudePermissionMode::AcceptEdits)),
        ("dontAsk", Some(ClaudePermissionMode::DontAsk)),
        ("bypassPermissions", Some(ClaudePermissionMode::BypassPermissions)),
        ("default", Some(ClaudePermissionMode::Default)),
    ] {
        let resp = post(json!(raw));
        assert_eq!(resp.status, 200, "{raw}");
        assert_eq!(executor.recorded.lock().unwrap().last().unwrap().permission_mode, expected);
    }

    let accepted = executor.recorded.lock().unwrap().len();
    for bad in [json!("plan"), json!("ACCEPTEDITS"), json!("--permission-mode"), json!(7)] {
        let resp = post(bad.clone());
        assert_eq!(resp.status, 400, "{bad}");
        let code = parse_json_body(&resp)["error"]["code"].clone();
        assert!(code == "invalid_permission_mode" || code == "invalid_request", "{code}");
    }
    let resp = post(json!("plan"));
    assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_permission_mode");
    // Rejected requests never reach the executor.
    assert_eq!(executor.recorded.lock().unwrap().len(), accepted);
}

#[test]
fn managed_and_per_model_burn_filter_auto_candidates_before_execution() {
    let status = quota_status_with_meters(10.0, 10.0, 20.0, 20.0, 30.0, 30.0, json!({}));
    let providers = json!({"bonsai":{"enabled":false}});
    let snap = Snapshot { status:&status.into(), providers:&providers };
    let executor = Arc::new(StubPromptExecutor::new("ok"));
    let policy = unique_temp_policy_path("auto-provider");
    let mut cfg = WebHostConfig::new()
        .with_managed_policy_path(policy.clone())
        .with_prompt_executor(executor.clone());
    let store = ToggleStore::new(policy.parent().unwrap());
    let patch = serde_json::from_value(json!({
        "burn_mode":{"claude":true},
        "burn_mode_models":{"claude-sonnet-5-5":false,"gpt-6.2-sol":true}
    })).unwrap();
    store.apply_patch(&patch, 1).unwrap();
    cfg.task_routing_toggles = Some(store);
    let send = || route_with_web_host(&http_post("/v1/prompt", br#"{"prompt":"Summarize this","provider":"auto"}"#, ""), &snap, &cfg, None, fixed_now());
    assert_eq!(send().status, 200);
    assert_eq!(executor.recorded.lock().unwrap()[0].provider, "codex");
    fs::write(&policy, r#"{"schema_version":1,"organization":"Org","limits":{"allowed_providers":["claude"]}}"#).unwrap();
    assert_eq!(send().status, 200);
    assert_eq!(executor.recorded.lock().unwrap()[1].provider, "claude");
}

#[test]
fn post_api_prompt_auto_routing_skips_capped_and_held_providers_without_blind_fallback() {
    let executor = Arc::new(StubPromptExecutor::new("routed ok"));
    let cfg = WebHostConfig::new().with_prompt_executor(executor);
    let providers = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": true },
        "antigravity": { "enabled": true },
        "bonsai": { "enabled": false }
    });

    // Case 1: Antigravity is capped (95% session >= 85% reserve) and Claude is on `hold`;
    // `auto` must skip both and route to Codex (20% session / 15% weekly).
    let status = quota_status_with_meters(
        10.0,
        10.0,
        20.0,
        15.0,
        95.0,
        50.0,
        json!({ "claude": "hold" }),
    );
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let payload = serde_json::to_vec(&json!({
        "prompt": "Route me safely",
        "provider": "auto"
    }))
    .unwrap();
    let resp = route_with_web_host(
        &http_post("/v1/prompt", &payload, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["provider"], "codex");
    assert!(!is_forbidden_model(body["model"].as_str().unwrap()));

    // Case 2: All enabled providers are capped or held -> fail closed (503, no blind fallback).
    let all_blocked_status = quota_status_with_meters(
        99.0,
        99.0,
        10.0,
        10.0,
        92.0,
        50.0,
        json!({ "codex": "hold" }),
    );
    let blocked_snap = Snapshot {
        status: &all_blocked_status.into(),
        providers: &providers,
    };
    let resp = route_with_web_host(
        &http_post("/v1/prompt", &payload, ""),
        &blocked_snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 503);
    assert_eq!(
        parse_json_body(&resp)["error"]["code"],
        "no_eligible_provider"
    );
}

#[test]
fn post_api_prompt_rejects_oversized_body_over_64kib() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let executor = Arc::new(StubPromptExecutor::new("unreachable"));
    let cfg = WebHostConfig::new().with_prompt_executor(executor);

    let big_prompt = "a".repeat(MAX_PROMPT_BODY_BYTES + 128);
    let payload = serde_json::to_vec(&json!({
        "prompt": big_prompt,
        "provider": "claude"
    }))
    .unwrap();
    assert!(payload.len() > MAX_PROMPT_BODY_BYTES);

    let resp = route_with_web_host(
        &http_post("/v1/prompt", &payload, ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 413);
    assert_eq!(parse_json_body(&resp)["error"]["code"], "payload_too_large");
}

#[test]
fn get_api_thread_output_validates_id_and_redacts_messages() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let reader = Arc::new(StubThreadReader::with_messages(vec![
        ThreadOutputMessage {
            role: "user".into(),
            content: "hello".into(),
            timestamp: Some("2026-12-08T12:00:00Z".into()),
        },
        ThreadOutputMessage {
            role: "assistant".into(),
            content: format!(
                "leaked token {} done",
                concat!("sk-ant-", "api03-1234567890abcdef1234567890abcdef")
            ),
            timestamp: None,
        },
    ]));
    let cfg = WebHostConfig::new().with_thread_output_reader(reader);

    // Valid thread ID with alphanumeric, `:`, `_`, `-`, `.` succeeds.
    let resp = route_with_web_host(
        &http_get("/v1/thread-output?id=mcp:launch:abc_123-v1.0", ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["thread_id"], "mcp:launch:abc_123-v1.0");
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    let redacted_content = body["messages"][1]["content"].as_str().unwrap();
    assert!(!redacted_content.contains("1234567890abcdef"));

    // Invalid / traversal / control-char IDs are rejected with 400.
    for bad_target in [
        "/v1/thread-output",
        "/v1/thread-output?id=",
        "/v1/thread-output?id=..",
        "/v1/thread-output?id=../secret",
        "/v1/thread-output?id=foo..bar",
        "/v1/thread-output?id=foo/bar",
        "/v1/thread-output?id=foo\\bar",
        "/v1/thread-output?id=%2e%2e",
        "/v1/thread-output?id=abc%00def",
        "/v1/thread-output?other=abc",
    ] {
        let resp = route_with_web_host(
            &http_get(bad_target, ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(
            resp.status, 400,
            "target {bad_target} must be rejected with 400"
        );
    }

    // Control characters fail validation directly too.
    assert!(!is_valid_thread_output_id("abc\ndef"));
    assert!(!is_valid_thread_output_id("abc\x00def"));
    assert!(!is_valid_thread_output_id("abc\tdef"));

    // Reader NotFound maps to 404.
    let cfg_missing =
        WebHostConfig::new().with_thread_output_reader(Arc::new(StubThreadReader::empty_not_found()));
    let resp = route_with_web_host(
        &http_get("/v1/thread-output?id=valid_id-1", ""),
        &snap,
        &cfg_missing,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 404);
}
