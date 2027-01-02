use super::*;
use crate::threads::NewThread;

#[test]
fn recorded_project_auto_enforces_worker_cap_but_explicit_send_survives() {
    let root = temp_dir("recorded-project-cap");
    let store = ThreadStore::open(&root).unwrap();
    fs::write(
        root.join("projects.json"),
        json!([{
            "id":"demo", "providers":["codex"], "orchestrator_thread_id":"lead",
            "target":{"provider":"codex"}
        }])
        .to_string(),
    )
    .unwrap();
    for id in ["member", "lead"] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: "Chat".into(),
                    project_id: Some("demo".into()),
                    provider: "codex".into(),
                    model: "gpt-6.3-astra".into(),
                },
                fixed_now(),
            )
            .unwrap();
    }
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let providers = json!({"codex":{"enabled":true}});
    for id in ["member", "lead"] {
        let send = |provider: &str, status: &Value| {
            let body = json!({"thread_id":id, "record_in_thread":true,
                "provider":provider, "prompt":"Continue"});
            route_with_web_host(
                &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
                &Snapshot {
                    status: &status.clone().into(),
                    providers: &providers,
                },
                &cfg,
                None,
                fixed_now(),
            )
        };
        let capped = quota_status_with_meters(10., 10., 85., 20., 10., 10., json!({}));
        let weekly = quota_status_with_meters(10., 10., 20., 90., 10., 10., json!({}));
        for status in [&capped, &weekly, &json!({})] {
            let denied = send("auto", status);
            assert_eq!(denied.status, 503, "{id}: {}", parse_json_body(&denied));
            assert_eq!(
                parse_json_body(&denied)["error"]["code"],
                "project_provider_unavailable"
            );
            assert!(exec.recorded.lock().unwrap().is_empty());
        }
        let explicit = send("codex", &capped);
        assert_eq!(explicit.status, 200, "{id}: {}", parse_json_body(&explicit));
        assert_eq!(
            exec.recorded.lock().unwrap().pop().unwrap().provider,
            "codex"
        );
    }
}

fn saved_bonsai_auto(prompt: &str, record: bool) -> Value {
    let root = temp_dir("saved-bonsai-policy");
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("local-chat".into()),
                title: "Chat".into(),
                project_id: None,
                provider: "bonsai".into(),
                model: "bonsai-2.5-27b".into(),
            },
            fixed_now(),
        )
        .unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, _) = cloud_snapshot_for_test()().unwrap();
    let providers = json!({"codex":{"enabled":true}, "bonsai":{"enabled":true},
        "claude":{"enabled":false}, "antigravity":{"enabled":false}});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let body = json!({"provider":"auto", "thread_id":"local-chat", "log_in_thread":!record, "record_in_thread":record, "prompt":prompt});
    let response = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(response.status, 200, "{}", parse_json_body(&response));
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].provider, "codex");
    assert_ne!(calls[0].model.as_deref(), Some("bonsai-2.5-27b"));
    parse_json_body(&response)["auto_classification"].clone()
}

#[test]
fn saved_local_cannot_override_high_risk_cloud_only() {
    for record in [false, true] {
        let policy = saved_bonsai_auto("Update JWT auth and rotate secret token in .env", record);
        assert_eq!(policy["is_high_risk"], true);
    }
}

#[test]
fn saved_local_cannot_override_research_category() {
    let policy = saved_bonsai_auto(
        "Research and compare relational database architectures",
        false,
    );
    assert_eq!(policy["is_high_risk"], false);
    assert_eq!(policy["category"], "research_analysis");
}

#[test]
fn saved_cloud_route_obeys_configured_task_pin() {
    let root = temp_dir("saved-cloud-pin");
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("cloud-chat".into()),
                title: "Chat".into(),
                project_id: None,
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
            },
            fixed_now(),
        )
        .unwrap();
    let toggles = ToggleStore::new(&root);
    let mut rules = crate::auto_task_routing::default_rules();
    rules[0].model = "claude-haiku-5-5".into();
    rules[0].match_keywords.push("palette".into());
    toggles
        .apply_patch(
            &crate::toggles::TogglePatch {
                auto_routing_rules: Some(rules),
                ..Default::default()
            },
            fixed_now().timestamp_millis(),
        )
        .unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    cfg.task_routing_toggles = Some(toggles);
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let body = json!({"thread_id":"cloud-chat","provider":"auto","log_in_thread":true,
        "prompt":"Adjust the palette"});
    let send = |body: &Value| {
        route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &Snapshot {
                status: &status.clone().into(),
                providers: &providers,
            },
            &cfg,
            None,
            fixed_now(),
        )
    };
    let response = send(&body);
    assert_eq!(response.status, 200, "{}", parse_json_body(&response));
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].provider, "claude");
    assert_eq!(calls[0].model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(calls[0].effort.as_deref(), Some("low"));
    drop(calls);
    fs::write(
        root.join("projects.json"),
        br#"[{"id":"demo","providers":["codex"]}]"#,
    )
    .unwrap();
    let mut restricted = body;
    restricted["project"] = json!("demo");
    let denied = send(&restricted);
    assert_eq!(denied.status, 503, "{}", parse_json_body(&denied));
    assert_eq!(
        parse_json_body(&denied)["error"]["code"],
        "project_provider_unavailable"
    );
    assert_eq!(exec.recorded.lock().unwrap().len(), 1);
}

fn saved_chat(provider: &str, model: &str) -> (PathBuf, ThreadStore) {
    let root = temp_dir("saved-route-chat");
    let store = ThreadStore::open(&root).unwrap();
    let id = "chat";
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Chat".into(),
                project_id: None,
                provider: provider.into(),
                model: model.into(),
            },
            fixed_now(),
        )
        .unwrap();
    (root, store)
}

#[test]
fn default_task_rules_keep_saved_models_on_auto() {
    for (provider, model) in [
        ("agy", "gemini-helium"),
        ("codex", "gpt-6.3-astra"),
        ("claude", "claude-opus-5-5"),
    ] {
        let (root, store) = saved_chat(provider, model);
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let mut cfg = WebHostConfig::new()
            .with_prompt_threads(Arc::new(Mutex::new(store)))
            .with_prompt_executor(exec.clone());
        cfg.task_routing_toggles = Some(ToggleStore::new(&root));
        let (status, mut providers) = cloud_snapshot_for_test()().unwrap();
        providers["antigravity"] = json!({"enabled":true});
        for record in [true, false] {
            let body = json!({"thread_id":"chat", "record_in_thread":record,
                "log_in_thread":!record, "provider":"auto", "prompt":"Summarize notes"});
            let response = route_with_web_host(
                &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
                &Snapshot {
                    status: &status.clone().into(),
                    providers: &providers,
                },
                &cfg,
                None,
                fixed_now(),
            );
            assert_eq!(response.status, 200, "{}", parse_json_body(&response));
            let call = exec.recorded.lock().unwrap().pop().unwrap();
            assert_eq!(call.provider, provider);
            assert_eq!(call.model.as_deref(), Some(model));
        }
    }
}

#[test]
fn saved_route_applies_persisted_pacing_before_task_selection() {
    for mode in ["never_hold", "never_hold_slow", "never_hold_auto"] {
        check_saved_route_pacing(mode);
    }
}

fn check_saved_route_pacing(mode: &str) {
    let (root, store) = saved_chat("codex", "gpt-6.3-astra");
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let toggles = ToggleStore::new(&root);
    let patch = serde_json::from_value(json!({
        "provider_pacing":{"codex":{"mode":mode}}
    }))
    .unwrap();
    toggles
        .apply_patch(&patch, fixed_now().timestamp_millis())
        .unwrap();
    cfg.task_routing_toggles = Some(toggles);
    let (mut status, providers) = cloud_snapshot_for_test()().unwrap();
    status["provider_pacing_modes"]["openai"] = json!("hold");
    let body = json!({"thread_id":"chat", "provider":"auto", "prompt":"Summarize notes"});
    let response = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &Snapshot {
            status: &status.clone().into(),
            providers: &providers,
        },
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(response.status, 200, "{}", parse_json_body(&response));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(call.model.as_deref(), Some("gpt-6.3-astra"));
}

#[test]
fn saved_cloud_aliases_obey_category_allowlists() {
    let req = serde_json::from_value(json!({"prompt":"Continue"})).unwrap();
    for (alias, allowed) in [
        ("agy", "gemini"),
        ("agy", "antigravity"),
        ("anthropic", "claude"),
        ("openai", "codex"),
    ] {
        let mut policy = AutoRoutePolicy {
            allowed_providers: vec![allowed.into()],
            ..Default::default()
        };
        assert!(prompt_provider_selection::allows_saved_route(
            &req, alias, "auto", &policy, None
        ));
        policy.allowed_providers = vec!["local".into()];
        assert!(!prompt_provider_selection::allows_saved_route(
            &req, alias, "auto", &policy, None
        ));
    }
}

#[test]
fn native_pin_survives_task_toggles_and_resumes_after_quota_reset() {
    struct Exhausted;
    impl PromptExecutor for Exhausted {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            assert_eq!(req.provider, "claude");
            assert_eq!(req.model.as_deref(), Some("claude-opus-5-5"));
            Err(PromptError::QuotaExhausted("quota".into()))
        }
    }
    let (root, store) = saved_chat("claude", "claude-opus-5-5");
    let store = Arc::new(Mutex::new(store));
    let mut cfg = WebHostConfig::new()
        .with_usage_limit_recovery()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(Arc::new(Exhausted));
    cfg.task_routing_toggles = Some(ToggleStore::new(&root));
    let now = fixed_now();
    let reset = now + chrono::Duration::minutes(2);
    let status = json!({"meters":{"claude":{"ok":true, "as_of":now.timestamp(),
        "five_hour":{"pct":100,"resets_at_epoch":reset.timestamp()}}}});
    let providers = json!({"claude":{"enabled":true}});
    let snap = Snapshot {
        status: &status.clone().into(),
        providers: &providers,
    };
    let body = json!({"thread_id":"chat","record_in_thread":true,"prompt":"Continue"});
    let response = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        now,
    );
    assert_eq!(
        parse_json_body(&response)["error"]["code"],
        "quota_exhausted"
    );
    assert!(cfg.take_due_prompt(&store, &status, now).is_none());
    let (held, lock) = cfg.take_due_prompt(&store, &status, reset).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("resumed"));
    cfg = cfg.with_prompt_executor(exec.clone());
    held.resume_with_lock(&snap, &cfg, reset, Some(lock));
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model.as_deref(), Some("claude-opus-5-5"));
    assert!(
        calls[0]
            .prompt
            .contains(crate::usage_limit_recovery::RESUME_TEXT)
    );
}

fn cleared_chat(manual: bool) -> (ThreadStore, String) {
    let (_, store) = saved_chat("codex", "gpt-6.3-astra");
    let before =
        append_thread_prompt_message(&store, "chat", "user", "Original notes", fixed_now())
            .unwrap();
    if manual {
        store
            .clear_with_handoff("chat", &before.id, "Keep the summary", fixed_now())
            .unwrap();
    } else {
        let plan = store
            .get_thread("chat")
            .unwrap()
            .plan_clear("Keep the summary", fixed_now())
            .unwrap();
        store.commit_auto_clear(plan).unwrap();
    }
    let thread = store.get_thread("chat").unwrap();
    let handoff = &thread.verified_history().unwrap().0[0];
    assert_eq!(handoff.kind.is_none(), manual);
    (store, handoff.content.clone())
}

fn browser_history(store: ThreadStore, history: Value) -> Vec<ChatMessage> {
    let body = json!({"thread_id":"chat", "provider":"auto", "log_in_thread":true,
        "prompt":"Continue", "history":history});
    prompt_history(store, body)
}

fn prompt_history(store: ThreadStore, body: Value) -> Vec<ChatMessage> {
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let response = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &Snapshot {
            status: &status.into(),
            providers: &providers,
        },
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(response.status, 200, "{}", parse_json_body(&response));
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    calls[0].history.clone()
}

#[test]
fn manual_clear_strips_stale_browser_turns_without_generated_provenance() {
    let (store, summary) = cleared_chat(true);
    append_thread_prompt_message(&store, "chat", "assistant", "New answer", fixed_now()).unwrap();
    let history = browser_history(store, json!([{"role":"user","content":"Original notes"}]));
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].content, summary);
    assert!(!history[0].generated_snapshot);
    assert_eq!(history[1].content, "New answer");
}

#[test]
fn manual_clear_duplicate_summary_never_retains_intervening_pre_clear_turns() {
    for (persisted_reply, include_latest_summary) in [(None, false), (None, true), (Some("Post-clear answer"), true)] {
        let (store, summary) = cleared_chat(true);
        if let Some(reply) = persisted_reply {
            append_thread_prompt_message(&store, "chat", "assistant", reply, fixed_now()).unwrap();
        }
        let mut turns = vec![
            json!({"role":"assistant","content":summary}),
            json!({"role":"user","content":"Secret pre-clear follow-up"}),
        ];
        if include_latest_summary {
            turns.push(json!({"role":"assistant","content":summary}));
            if let Some(reply) = persisted_reply {
                turns.push(json!({"role":"assistant","content":reply}));
            }
        }
        let history = browser_history(store, Value::Array(turns));
        let expected: Vec<&str> = std::iter::once(summary.as_str())
            .chain(persisted_reply)
            .collect();
        assert_eq!(
            history.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            expected
        );
        assert!(!history[0].generated_snapshot);
    }
}

#[test]
fn recorded_auto_ml_title_excludes_claude_with_empty_history() {
    let root = temp_dir("recorded-ml-title");
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("ml-title-thread".into()),
                title: "Colab Qwen ML fine-tuning notes".into(),
                project_id: None,
                provider: "claude".into(),
                model: "claude-sonnet-5-5".into(),
            },
            fixed_now(),
        )
        .unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let status = quota_status_with_meters(10., 10., 10., 10., 10., 10., json!({}));
    let providers = json!({"claude":{"enabled":true}, "codex":{"enabled":true}});
    let body = json!({
        "prompt": "Summarize next steps",
        "provider": "auto",
        "thread_id": "ml-title-thread",
        "record_in_thread": true,
        "history": []
    });
    let res = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &Snapshot {
            status: &status.clone().into(),
            providers: &providers,
        },
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(res.status, 409, "unexpected body: {}", parse_json_body(&res));
    assert_eq!(
        parse_json_body(&res)["error"]["code"],
        "claude_ml_context_excluded"
    );
    assert!(exec.recorded.lock().unwrap().is_empty());

    // Browser Auto on the same Claude-saved ML-titled thread also rejects 409 even with omitted history.
    let browser_auto = route_with_web_host(
        &http_post(
            "/v1/prompt",
            json!({"prompt":"Summarize next steps","provider":"auto","thread_id":"ml-title-thread","log_in_thread":true})
                .to_string()
                .as_bytes(),
            "",
        ),
        &Snapshot {
            status: &status.into(),
            providers: &providers,
        },
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(browser_auto.status, 409, "unexpected body: {}", parse_json_body(&browser_auto));
    assert_eq!(
        parse_json_body(&browser_auto)["error"]["code"],
        "claude_ml_context_excluded"
    );
    assert!(exec.recorded.lock().unwrap().is_empty());
}

#[test]
fn explicit_auto_effort_receives_configured_task_effort_on_saved_route() {
    let root = temp_dir("auto-effort-saved-route");
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("chat".into()),
                title: "Chat".into(),
                project_id: None,
                provider: "claude".into(),
                model: "claude-haiku-5-5".into(),
            },
            fixed_now(),
        )
        .unwrap();
    let toggles = ToggleStore::new(&root);
    let mut rules = crate::auto_task_routing::default_rules();
    rules[0].model = "claude-haiku-5-5".into();
    rules[0].match_keywords.push("summarize links".into());
    toggles
        .apply_patch(
            &crate::toggles::TogglePatch {
                auto_routing_rules: Some(rules),
                ..Default::default()
            },
            fixed_now().timestamp_millis(),
        )
        .unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    cfg.task_routing_toggles = Some(toggles);
    let status = quota_status_with_meters(10., 10., 10., 10., 10., 10., json!({}));
    let providers = json!({"claude":{"enabled":true}});
    let body = json!({
        "prompt": "Summarize links",
        "provider": "auto",
        "effort": "auto",
        "thread_id": "chat",
        "log_in_thread": true
    });
    let res = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &Snapshot {
            status: &status.into(),
            providers: &providers,
        },
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(res.status, 200, "unexpected body: {}", parse_json_body(&res));
    let sent = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(sent.provider, "claude");
    assert_eq!(sent.effort.as_deref(), Some("low"));
}

#[test]
fn stale_browser_history_is_rebuilt_from_verified_clear_without_pending_prompt() {
    check_pending_prompt(false);
}

#[test]
fn matched_browser_history_omits_trailing_pending_prompt() {
    check_pending_prompt(true);
}

#[test]
fn matched_boundary_keeps_a_different_trailing_turn() {
    let (store, snapshot) = cleared_chat(false);
    append_thread_prompt_message(&store, "chat", "user", "Continue", fixed_now()).unwrap();
    let history = browser_history(
        store,
        json!([
            {"role":"assistant","content":snapshot},
            {"role":"user","content":"Other browser turn"}
        ]),
    );
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].content, "Other browser turn");
}

fn check_pending_prompt(matched: bool) {
    let (store, snapshot) = cleared_chat(false);
    for (role, content) in [
        ("user", "New question"),
        ("assistant", "Verified answer"),
        ("user", "Continue"),
    ] {
        append_thread_prompt_message(&store, "chat", role, content, fixed_now()).unwrap();
    }
    let mut client = json!([{"role":"user","content":"stale pre-clear text"},
        {"role":"assistant","content":snapshot}, {"role":"user","content":"New question"},
        {"role":"assistant","content":"Stale unredacted answer"}]);
    if matched {
        client[3]["content"] = json!("Verified answer");
        client
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"Continue"}));
    }
    let history = browser_history(store, client);
    assert_eq!(
        history
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        [snapshot.as_str(), "New question", "Verified answer"]
    );
    assert!(history[0].verified_handoff && history[0].generated_snapshot);
}

#[test]
fn rebuilt_browser_history_reserves_snapshot_and_bounds_items_and_serialized_bytes() {
    for padding in [String::new(), "\n".repeat(8_000)] {
        let (store, snapshot) = cleared_chat(false);
        let total = if padding.is_empty() {
            MAX_PROMPT_HISTORY_ITEMS + 3
        } else {
            8
        };
        for index in 0..total {
            append_thread_prompt_message(
                &store,
                "chat",
                "assistant",
                &format!("turn {index}{padding}end"),
                fixed_now(),
            )
            .unwrap();
        }
        let history = browser_history(store, json!([{"role":"user","content":"stale"}]));
        assert_eq!(history[0].content, snapshot);
        assert!(history[0].generated_snapshot);
        let expected = if padding.is_empty() {
            MAX_PROMPT_HISTORY_ITEMS
        } else {
            5
        };
        assert_eq!(history.len(), expected);
        for (offset, item) in history[1..].iter().rev().enumerate() {
            assert_eq!(
                item.content,
                format!("turn {}{padding}end", total - 1 - offset)
            );
        }
    }
}

#[test]
fn custom_core_model_with_auto_provider_is_not_overwritten_by_saved_thread_model() {
    let root = temp_dir("core-model-over-saved");
    let store = ThreadStore::open(&root).unwrap();
    store.create_thread(NewThread {
        id: Some("chat".into()), title: "Chat".into(), project_id: None,
        provider: "claude".into(), model: "claude-haiku-5-5".into(),
    }, fixed_now()).unwrap();
    let spec: Value = serde_json::from_str(include_str!("../../../../../docs/custom-core.schema.json")).unwrap();
    let mut core = spec["examples"][0].clone();
    core["provider"] = json!("auto");
    core["model"] = json!("gemini-4-neon");
    core["instructions"] = json!("Keep Core model.");
    std::fs::write(root.join("custom-cores.json"), json!([core]).to_string()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store))).with_prompt_executor(exec.clone());
    cfg.core_dir = Some(root);
    let status = quota_status_with_meters(10., 10., 10., 10., 10., 10., json!({}));
    let providers = json!({"claude":{"enabled":true},"gemini":{"enabled":true}});
    let body = json!({"core_id":"user-review","prompt":"Review this","provider":"auto","thread_id":"chat","log_in_thread":true});
    let res = route_with_web_host(&http_post("/v1/prompt", body.to_string().as_bytes(), ""), &Snapshot { status: &status.into(), providers: &providers }, &cfg, None, fixed_now());
    assert_eq!(res.status, 200, "unexpected body: {}", parse_json_body(&res));
    let sent = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(sent.provider, "gemini");
    assert_eq!(sent.model.as_deref(), Some("gemini-4-neon"));
}

#[test]
fn explicit_auto_or_empty_model_receives_configured_task_model_on_saved_provider() {
    for raw_model in ["auto", ""] {
        let root = temp_dir(&format!("auto-model-saved-provider-{}", raw_model.len()));
        let store = ThreadStore::open(&root).unwrap();
        store.create_thread(NewThread {
            id: Some("chat".into()), title: "Chat".into(), project_id: None,
            provider: "claude".into(), model: "auto".into(),
        }, fixed_now()).unwrap();
        let toggles = ToggleStore::new(&root);
        let mut rules = crate::auto_task_routing::default_rules();
        rules[0].model = "auto".into();
        rules[0].match_keywords.push("summarize links".into());
        toggles.apply_patch(&crate::toggles::TogglePatch {
            auto_routing_rules: Some(rules), ..Default::default()
        }, fixed_now().timestamp_millis()).unwrap();
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let mut cfg = WebHostConfig::new()
            .with_prompt_threads(Arc::new(Mutex::new(store)))
            .with_prompt_executor(exec.clone());
        cfg.task_routing_toggles = Some(toggles);
        let status = quota_status_with_meters(10., 10., 10., 10., 10., 10., json!({}));
        let providers = json!({"claude":{"enabled":true},"gemini":{"enabled":true}});
        let body = json!({"prompt":"Summarize links","provider":"auto","model":raw_model,"effort":"auto","thread_id":"chat","log_in_thread":true});
        let res = route_with_web_host(&http_post("/v1/prompt", body.to_string().as_bytes(), ""), &Snapshot { status: &status.into(), providers: &providers }, &cfg, None, fixed_now());
        assert_eq!(res.status, 200, "unexpected body: {}", parse_json_body(&res));
        let sent = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(sent.provider, "claude");
        assert_eq!(sent.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(sent.effort.as_deref(), Some("low"));
    }
}

#[test]
fn recorded_ml_title_blocks_custom_core_claude_override_with_omitted_provider() {
    let root = temp_dir("recorded-ml-title-core-claude");
    let store = ThreadStore::open(&root).unwrap();
    store.create_thread(NewThread {
        id: Some("chat".into()), title: "ML notes".into(), project_id: None,
        provider: "codex".into(), model: "gpt-6.3-astra".into(),
    }, fixed_now()).unwrap();
    let spec: Value = serde_json::from_str(include_str!("../../../../../docs/custom-core.schema.json")).unwrap();
    let mut core = spec["examples"][0].clone();
    core["provider"] = json!("claude");
    core["model"] = json!("claude-sonnet-5-5");
    std::fs::write(root.join("custom-cores.json"), json!([core]).to_string()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store))).with_prompt_executor(exec.clone());
    cfg.core_dir = Some(root);
    let status = quota_status_with_meters(10., 10., 10., 10., 10., 10., json!({}));
    let providers = json!({"claude":{"enabled":true},"codex":{"enabled":true}});
    let body = json!({"core_id":"user-review","prompt":"Continue","thread_id":"chat","record_in_thread":true});
    let res = route_with_web_host(&http_post("/v1/prompt", body.to_string().as_bytes(), ""), &Snapshot { status: &status.into(), providers: &providers }, &cfg, None, fixed_now());
    assert_eq!(res.status, 409, "unexpected body: {}", parse_json_body(&res));
    assert_eq!(parse_json_body(&res)["error"]["code"], "claude_ml_context_excluded");
    assert!(exec.recorded.lock().unwrap().is_empty());
}

#[test]
fn scheduled_auto_inherited_claude_route_uses_ml_model_for_ml_titled_thread() {
    let root = temp_dir("scheduled-auto-ml-title-claude");
    let store = ThreadStore::open(&root).unwrap();
    store.create_thread(NewThread {
        id: Some("chat".into()), title: "ML notes".into(), project_id: None,
        provider: "claude".into(), model: "claude-sonnet-5-5".into(),
    }, fixed_now()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store))).with_prompt_executor(exec.clone());
    (cfg.scheduled_turn, cfg.schedule_auto) = (true, true);
    let status = quota_status_with_meters(10., 10., 10., 10., 10., 10., json!({}));
    let providers = json!({"claude":{"enabled":true},"codex":{"enabled":true}});
    let body = json!({"prompt":"Continue","thread_id":"chat","record_in_thread":true});
    let res = route_with_web_host(&http_post("/v1/prompt", body.to_string().as_bytes(), ""), &Snapshot { status: &status.into(), providers: &providers }, &cfg, None, fixed_now());
    assert_eq!(res.status, 200, "unexpected body: {}", parse_json_body(&res));
    let calls = exec.recorded.lock().unwrap();
    // The thread's saved model is not approved for ML work, so it must never run.
    let sent: Vec<_> = calls.iter().map(|req| (req.provider.as_str(), req.model.as_deref())).collect();
    assert_eq!(sent, [("claude", Some("claude-opus-5-6"))]);
}
