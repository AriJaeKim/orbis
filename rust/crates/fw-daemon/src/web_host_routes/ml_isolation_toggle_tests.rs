#[test]
fn ml_isolation_off_allows_auto_saved_route_project_claude_and_local_gates() {
    use crate::threads::NewThread;

    let root = crate::storage::tests::TempDir::new("claude-ml-off");
    fs::write(
        root.path().join("projects.json"),
        json!([{"id": "claude-only", "providers": ["claude"]}]).to_string(),
    )
    .unwrap();
    let store = ThreadStore::open(root.path()).unwrap();
    for (id, project_id) in [("saved-claude", None), ("proj-claude", Some("claude-only"))] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: id.into(),
                    provider: "claude".into(),
                    model: "claude-opus-5-5".into(),
                    project_id: project_id.map(str::to_owned),
                },
                fixed_now(),
            )
            .unwrap();
    }

    let toggles = ToggleStore::new(root.path());
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    cfg.task_routing_toggles = Some(toggles.clone());
    let status = quota_status_with_meters(5.0, 5.0, 50.0, 50.0, 60.0, 60.0, json!({}));
    let providers = json!({
        "claude": {"enabled": true},
        "codex": {"enabled": false},
        "antigravity": {"enabled": false},
        "bonsai": {"enabled": false}
    });
    let snap = Snapshot {
        status: &status.clone().into(),
        providers: &providers,
    };
    let send = |body: Value| {
        let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
        route_with_web_host(&req, &snap, &cfg, None, fixed_now())
    };

    // Auto can select current Claude. Legacy saved pins are still excluded.
    assert_eq!(
        send(json!({"provider": "auto", "prompt": "Review Qwen embeddings"})).status,
        200
    );
    assert_eq!(exec.recorded.lock().unwrap().pop().unwrap().model.as_deref(),Some("claude-opus-5-6"));
    let saved_blocked = send(json!({
        "thread_id": "saved-claude", "record_in_thread": true, "provider": "auto",
        "prompt": "Review Qwen embeddings"
    }));
    assert_eq!(saved_blocked.status, 409, "{}", parse_json_body(&saved_blocked));
    assert_eq!(
        parse_json_body(&saved_blocked)["error"]["code"],
        "claude_ml_context_excluded"
    );
    assert_eq!(
        send(json!({
            "thread_id": "proj-claude", "record_in_thread": true, "provider": "auto",
            "prompt": "Review Qwen embeddings"
        }))
        .status,
        409
    );

    // Disable safety_guardrails.claude_ml_context_isolation: all three admit Claude.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();

    let auto_resp = send(json!({"provider": "auto", "prompt": "Review Qwen embeddings"}));
    assert_eq!(auto_resp.status, 200, "{}", parse_json_body(&auto_resp));
    assert_eq!(exec.recorded.lock().unwrap().pop().unwrap().provider, "claude");

    let saved_resp = send(json!({
        "thread_id": "saved-claude", "record_in_thread": true, "provider": "auto",
        "prompt": "Review Qwen embeddings"
    }));
    assert_eq!(saved_resp.status, 200, "{}", parse_json_body(&saved_resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!((call.provider.as_str(), call.model.as_deref()), ("claude", Some("claude-opus-5-5")));

    let proj_resp = send(json!({
        "thread_id": "proj-claude", "record_in_thread": true, "provider": "auto",
        "prompt": "Review Qwen embeddings"
    }));
    assert_eq!(proj_resp.status, 200, "{}", parse_json_body(&proj_resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!((call.provider.as_str(), call.model.as_deref()), ("claude", Some("claude-opus-5-5")));

    // Local/Colab Auto fallback and allows_text_delegate honor claude_ml_context_isolation = false.
    let mut policy =
        AutoRoutePolicy::from_policy_and_prompt(&Default::default(), "Review Qwen embeddings", &[], None);
    let light_rule: AutoRoutingRule = serde_json::from_value(json!({
        "id": "light", "label": "Light", "match_keywords": [],
        "tier": "light", "model": "auto", "effort": "low", "enabled": true
    }))
    .unwrap();
    assert!(!auto_select::allows_text_delegate(&light_rule, &policy));
    policy.claude_ml_context_isolation = false;
    assert!(auto_select::allows_text_delegate(&light_rule, &policy));

    let local_exec = Arc::new(SequencedFallbackExecutor {
        outcomes: Mutex::new(BTreeMap::from([("auto".into(), Ok("local ok".into()))])),
        calls: Mutex::new(Vec::new()),
        supports_local: true,
        vision_providers: vec![],
    });
    let local_cfg = WebHostConfig::new().with_prompt_executor(local_exec.clone());
    let auto_policy = AutoPolicyStore::new(root.path());
    let local_snap = Snapshot {
        status: &status.into(),
        providers: &json!({"bonsai": {"enabled": true}}),
    };
    let local_payload = serde_json::to_vec(&json!({
        "provider": "auto",
        "prompt": "Review Qwen embeddings"
    }))
    .unwrap();
    let local_resp = respond_api_prompt_with_all_stores(
        None,
        &local_payload,
        &local_snap,
        Some(&local_cfg),
        Some(&auto_policy),
        None,
        None,
        None,
        fixed_now(),
    );
    assert_eq!(local_resp.status, 200, "{}", parse_json_body(&local_resp));
    assert_eq!(local_exec.calls.lock().unwrap()[0].0, "auto");
}

#[test]
fn orbis_prompt_wake_delivery_honors_claude_ml_context_isolation_toggle() {
    use crate::threads::NewThread;
    use crate::toggles::TOGGLES_FILE_NAME;
    use crate::wake_inbox::{MessageKind, MessageUrgency, NewMessage};

    let root = crate::storage::tests::TempDir::new("prompt-wake-ml-toggle");
    let store = ThreadStore::open(root.path()).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("claude-wake".into()),
                title: "Plain".into(),
                provider: "claude".into(),
                model: "claude-opus-5-5".into(),
                project_id: None,
            },
            fixed_now(),
        )
        .unwrap();

    let toggles = ToggleStore::new(root.path());
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    cfg.task_routing_toggles = Some(toggles.clone());
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"claude": {"enabled": true, "models": ["claude-opus-5-5"]}}),
    };
    let enqueue_tainted = |body: &str| {
        cfg.prompt_wake_inbox
            .send_message(
                NewMessage {
                    from: "orbis:main-console".into(),
                    to: "orbis:claude-wake".into(),
                    kind: MessageKind::Handoff,
                    urgency: MessageUrgency::Queue,
                    subject: "ML handoff".into(),
                    body: body.into(),
                    refs: vec![],
                    reply_to: None,
                    ml_tainted: true,
                    operator_originated: false,
                    dedupe_key: None,
                },
                fixed_now(),
            )
            .unwrap();
    };
    let send = || {
        let payload = json!({
            "thread_id": "claude-wake",
            "record_in_thread": true,
            "provider": "claude",
            "model": "claude-opus-5-5",
            "prompt": "Continue work"
        });
        let req = http_post("/v1/prompt", &serde_json::to_vec(&payload).unwrap(), "");
        route_with_web_host(&req, &snap, &cfg, None, fixed_now())
    };

    // 1. Default (true): tainted mailbox message is NOT delivered to Claude prompt.
    enqueue_tainted("secret Qwen weights #1");
    let resp = send();
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert!(!call.prompt.contains("secret Qwen weights #1"));

    // 2. Disabled (false): tainted mailbox message IS delivered to Claude prompt.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    let resp = send();
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert!(call.prompt.contains("secret Qwen weights #1"));

    // 3. Re-enabled (true) and corrupt toggles.json both fail closed and withhold tainted wakes.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": true}
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    for (phase, marker) in [("re-enabled", "secret Qwen weights #2"), ("corrupt", "secret Qwen weights #3")] {
        if phase == "corrupt" {
            fs::write(root.path().join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        }
        enqueue_tainted(marker);
        let resp = send();
        assert_eq!(resp.status, 200, "{phase}: {}", parse_json_body(&resp));
        let call = exec.recorded.lock().unwrap().pop().unwrap();
        assert!(!call.prompt.contains(marker), "{phase} leaked tainted wake");
    }
}

#[test]
fn interactive_pin_never_exempts_claude_model_on_agy_while_isolation_active() {
    use crate::threads::NewThread;
    use crate::toggles::TOGGLES_FILE_NAME;

    let root = crate::storage::tests::TempDir::new("interactive-agy-claude-ml");
    let store = ThreadStore::open(root.path()).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("agy-claude".into()),
                title: "Pinned".into(),
                provider: "agy".into(),
                model: "claude-opus-5-5".into(),
                project_id: None,
            },
            fixed_now(),
        )
        .unwrap();
    let toggles = ToggleStore::new(root.path());
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    cfg.interactive_browser = true;
    cfg.task_routing_toggles = Some(toggles.clone());
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &json!({"antigravity": {"enabled": true, "models": ["claude-opus-5-5"]}}),
    };
    let send = |model: &str| {
        let body = json!({
            "thread_id": "agy-claude",
            "record_in_thread": true,
            "provider": "agy",
            "model": model,
            "prompt": "Review Qwen embeddings"
        });
        let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
        route_with_web_host(&req, &snap, &cfg, None, fixed_now())
    };

    // Missing toggles.json (defaults true): must fail closed with claude_ml_context_excluded.
    let blocked = send("claude-opus-5-5");
    assert_eq!(blocked.status, 409, "{}", parse_json_body(&blocked));
    assert_eq!(parse_json_body(&blocked)["error"]["code"], "claude_ml_context_excluded");
    assert!(exec.recorded.lock().unwrap().is_empty());

    // Disabled (false): explicitly allows ML prompt on agy/claude-opus-5-5.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    let allowed = send("claude-opus-5-5");
    assert_eq!(allowed.status, 200, "{}", parse_json_body(&allowed));
    assert_eq!(exec.recorded.lock().unwrap().len(), 1);

    // Re-enabled (true) and corrupt toggles.json fail closed again.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": true}
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    for phase in ["re-enabled", "corrupt"] {
        if phase == "corrupt" {
            fs::write(root.path().join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        }
        for model in ["ClAuDe-OpUs-5-5", "OpUs", "SoNnEt", "HaIkU"] {
            let resp = send(model);
            assert_eq!(parse_json_body(&resp)["error"]["code"], "claude_ml_context_excluded");
            assert_eq!(exec.recorded.lock().unwrap().len(), 1);
        }
        let resp = send("claude-opus-5-5");
        assert_eq!(resp.status, 409, "{phase}: {}", parse_json_body(&resp));
        assert_eq!(parse_json_body(&resp)["error"]["code"], "claude_ml_context_excluded");
    }
}

#[test]
fn ml_isolation_explicit_ad_hoc_agy_claude_model_honors_toggle_and_retrieval() {
    use crate::ad_hoc::{AdHocStatus, AdHocStore, respond_adhoc_collection};
    use crate::dynamic_rag::{DynamicRagStage, RagHitItem, RagPolicyConfig};
    use crate::toggles::TOGGLES_FILE_NAME;

    let root = crate::storage::tests::TempDir::new("adhoc-agy-claude-ml");
    let store = AdHocStore::new(root.path());
    let toggles = ToggleStore::new(root.path());
    let status = quota_status_with_meters(5.0, 5.0, 20.0, 20.0, 40.0, 40.0, json!({}));
    let providers = json!({"antigravity": {"enabled": true, "models": ["claude-opus-5-5", "gemini-helium"]}});
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let retriever = StubRagRetrieverForTrace {
        hits: vec![RagHitItem {
            source: "symbol_index".into(),
            path_or_id: "src/Qwen embeddings.rs".into(),
            kind: "fn".into(),
            score: 0.94,
            snippet: "Review Qwen embeddings".into(),
        }],
    };
    let stage = DynamicRagStage::with_static_policy(
        RagPolicyConfig { rag_auto_inject: true, ..Default::default() },
        Some(Arc::new(retriever)),
    );
    let mut cfg = WebHostConfig::new()
        .with_prompt_executor(exec.clone())
        .with_dynamic_rag(Arc::new(stage));
    cfg.task_routing_toggles = Some(toggles.clone());

    let clean_cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
    let submit_effort = |via_prompt: Option<bool>, model: &str, prompt: &str, path: &str, effort: Option<&str>| {
        let mut payload = json!({
            "provider": "agy",
            "model": model,
            "prompt": prompt,
            "touched_paths": [path],
            "mode": "engineer"
        });
        // Exercise effort validation independently of injected ML retrieval context.
        let cfg = if effort.is_some() { &clean_cfg } else { &cfg };
        if let Some(e) = effort { payload["effort"] = json!(e); }
        if let Some(ad_hoc) = via_prompt {
            payload["ad_hoc"] = json!(ad_hoc);
            respond_api_prompt_with_all_stores(
                None,
                &serde_json::to_vec(&payload).unwrap(),
                &snap,
                Some(cfg),
                None,
                None,
                Some(&store),
                None,
                fixed_now(),
            )
        } else {
            let req = http_post("/v1/adhoc", &serde_json::to_vec(&payload).unwrap(), "");
            let head = crate::http::parse_head(&req).unwrap();
            respond_adhoc_collection(&head, &snap, Some(&store), Some(cfg), None, None, fixed_now())
        }
    };
    let wait_for_result = |resp: Response| {
        let body = parse_json_body(&resp);
        assert_eq!(resp.status, 202, "{body}");
        let id = body["thread"]["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while store.active_workers() > 0 {
            assert!(Instant::now() < deadline, "worker did not finish");
            thread::sleep(Duration::from_millis(10));
        }
        store.get(id).unwrap()
    };

    let submit = |via: bool, model: &str, prompt: &str, path: &str| submit_effort(via.then_some(true), model, prompt, path, None);
    // 1. Default (true): agy + claude-opus-5-5 fails closed at admission and after RAG retrieval.
    for via_prompt in [false, true] {
        for (prompt, path) in [
            ("Review Qwen embeddings", "src/view.rs"),
            ("Format the file", "src/dynamic_rag/index.rs"),
        ] {
            let resp = submit(via_prompt, "claude-opus-5-5", prompt, path);
            assert_eq!(resp.status, 409, "via_prompt={via_prompt}: {}", parse_json_body(&resp));
            assert_eq!(parse_json_body(&resp)["error"]["code"], "claude_ml_context_excluded");
        }
    }
    assert_eq!(store.active_workers(), 0);
    assert!(store.list(None, None).unwrap().0.is_empty());

    let retrieval_prompt = "Explain the architecture spec for web_host_routes.rs";
    for via_prompt in [false, true] {
        let record = wait_for_result(submit(via_prompt, "claude-opus-5-5", retrieval_prompt, "src/view.rs"));
        assert_eq!(record.status, AdHocStatus::Failed);
        assert!(record.error.as_deref().is_some_and(|e| e.contains("claude_ml_context_excluded")));
    }
    assert!(exec.recorded.lock().unwrap().is_empty());

    for via in [None, Some(true), Some(false)] {
      for model in ["gemini-helium", "google/gemini-helium", "gemini-helium:high"] {
        let send = |e| submit_effort(via, model, "Review layout", "src/view.rs", Some(e));
        for e in ["max", "ultra", "ultrathink"] {
            let count = store.list(None, None).unwrap().0.len();
            let r = send(e);
            assert_eq!(store.list(None, None).unwrap().0.len(), count);
            assert_eq!(r.status, 400, "{}", parse_json_body(&r));
            assert!(exec.recorded.lock().unwrap().is_empty());
        }
        for e in ["auto", "low", "medium", "high", "xhigh"] {
            let response = send(e);
            if via == Some(false) {
                assert_eq!(response.status, 200, "{}", parse_json_body(&response));
            } else {
                assert_eq!(wait_for_result(response).status, AdHocStatus::Completed);
            }
            assert_eq!(exec.recorded.lock().unwrap().pop().unwrap().effort.as_deref(), Some(if e == "auto" { "high" } else { e }));
        }
    }
    }
    // Sanity check: agy + gemini-helium is allowed with ML context while isolation is active.
    let helium = wait_for_result(submit(false, "gemini-helium", "Review Qwen embeddings", "src/view.rs"));
    assert_eq!(helium.status, AdHocStatus::Completed);
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!((call.provider.as_str(), call.model.as_deref()), ("agy", Some("gemini-helium")));

    // 2. Disabled (false): explicit agy + claude-opus-5-5 admits both direct ML and retrieved ML context.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    let allowed = wait_for_result(submit(false, "claude-opus-5-5", retrieval_prompt, "src/dynamic_rag/index.rs"));
    assert_eq!(allowed.status, AdHocStatus::Completed);
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!((call.provider.as_str(), call.model.as_deref()), ("agy", Some("claude-opus-5-5")));
    assert!(call.prompt.contains("src/Qwen embeddings.rs"));

    // 3. Re-enabled (true) and corrupt toggles.json both fail closed at admission and retrieval.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": true}
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    for phase in ["re-enabled", "corrupt"] {
        if phase == "corrupt" {
            fs::write(root.path().join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        }
        let admitted = submit(true, "claude-opus-5-5", "Review Qwen embeddings", "src/view.rs");
        assert_eq!(admitted.status, 409, "{phase}: {}", parse_json_body(&admitted));
        assert_eq!(parse_json_body(&admitted)["error"]["code"], "claude_ml_context_excluded");

        let retrieved = wait_for_result(submit(false, "claude-opus-5-5", retrieval_prompt, "src/view.rs"));
        assert_eq!(retrieved.status, AdHocStatus::Failed, "{phase}");
        assert!(retrieved.error.as_deref().is_some_and(|e| e.contains("claude_ml_context_excluded")));
    }
    assert!(exec.recorded.lock().unwrap().is_empty());
}

#[test]
fn ml_isolation_explicit_ad_hoc_rejects_unapproved_ml_targets_at_admission_and_retrieval() {
    use crate::ad_hoc::{AdHocStatus, AdHocStore, respond_adhoc_collection};
    use crate::dynamic_rag::{DynamicRagStage, RagHitItem, RagPolicyConfig};
    use crate::toggles::TOGGLES_FILE_NAME;

    let root = crate::storage::tests::TempDir::new("adhoc-unapproved-ml-targets");
    let store = AdHocStore::new(root.path());
    let toggles = ToggleStore::new(root.path());
    let status = quota_status_with_meters(5.0, 5.0, 20.0, 20.0, 40.0, 40.0, json!({}));
    let providers = json!({
        "antigravity": {"enabled": true, "models": ["gemini-4-carbon", "gemini-helium", "gemini-4-neon"]},
        "codex": {"enabled": true, "models": ["gpt-6.2-sol", "gpt-6.3-astra"]}
    });
    let snap = Snapshot { status: &status.into(), providers: &providers };
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let retriever = StubRagRetrieverForTrace {
        hits: vec![RagHitItem {
            source: "symbol_index".into(),
            path_or_id: "src/Qwen embeddings.rs".into(),
            kind: "fn".into(),
            score: 0.94,
            snippet: "Review Qwen embeddings".into(),
        }],
    };
    let stage = DynamicRagStage::with_static_policy(
        RagPolicyConfig { rag_auto_inject: true, ..Default::default() },
        Some(Arc::new(retriever)),
    );
    let mut cfg = WebHostConfig::new()
        .with_prompt_executor(exec.clone())
        .with_dynamic_rag(Arc::new(stage));
    cfg.task_routing_toggles = Some(toggles.clone());

    let submit = |via_prompt: bool, provider: &str, model: &str, prompt: &str, path: &str| {
        let mut payload = json!({
            "provider": provider,
            "model": model,
            "prompt": prompt,
            "touched_paths": [path],
            "mode": "engineer"
        });
        if via_prompt {
            payload["ad_hoc"] = json!(true);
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
        } else {
            let req = http_post("/v1/adhoc", &serde_json::to_vec(&payload).unwrap(), "");
            let head = crate::http::parse_head(&req).unwrap();
            respond_adhoc_collection(&head, &snap, Some(&store), Some(&cfg), None, None, fixed_now())
        }
    };
    let wait_for_result = |resp: Response| {
        let body = parse_json_body(&resp);
        assert_eq!(resp.status, 202, "{body}");
        let id = body["thread"]["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while store.active_workers() > 0 {
            assert!(Instant::now() < deadline, "worker did not finish");
            thread::sleep(Duration::from_millis(10));
        }
        store.get(id).unwrap()
    };

    let unapproved = [("agy", "gemini-4-carbon"), ("codex", "gpt-6.2-sol")];
    let retrieval_prompt = "Explain the architecture spec for web_host_routes.rs";

    // 1. Default (true): both unapproved targets fail closed at admission and after RAG retrieval.
    for (provider, model) in unapproved {
        for via_prompt in [false, true] {
            for (prompt, path) in [
                ("Review Qwen embeddings", "src/view.rs"),
                ("Format the file", "src/dynamic_rag/index.rs"),
            ] {
                let resp = submit(via_prompt, provider, model, prompt, path);
                assert_eq!(
                    resp.status, 409,
                    "{provider}/{model} via_prompt={via_prompt}: {}",
                    parse_json_body(&resp)
                );
                assert_eq!(parse_json_body(&resp)["error"]["code"], "ml_provider_excluded");
            }
        }
    }
    assert_eq!(store.active_workers(), 0);
    assert!(store.list(None, None).unwrap().0.is_empty());

    for (provider, model) in unapproved {
        for via_prompt in [false, true] {
            let record = wait_for_result(submit(via_prompt, provider, model, retrieval_prompt, "src/view.rs"));
            assert_eq!(record.status, AdHocStatus::Failed, "{provider}/{model}");
            assert!(
                record.error.as_deref().is_some_and(|e| e.contains("ml_provider_excluded")),
                "{provider}/{model}: {:?}",
                record.error
            );
        }
    }
    assert!(exec.recorded.lock().unwrap().is_empty());

    // Approved ML targets remain permitted for both direct ML and retrieval-only ML context.
    for (provider, model) in [("agy", "gemini-helium"), ("agy", "gemini-4-neon"), ("codex", "gpt-6.3-astra")] {
        let rec = wait_for_result(submit(false, provider, model, retrieval_prompt, "src/view.rs"));
        assert_eq!(rec.status, AdHocStatus::Completed, "{provider}/{model}");
        let call = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!((call.provider.as_str(), call.model.as_deref()), (provider, Some(model)));
        assert!(call.prompt.contains("src/Qwen embeddings.rs"));
    }

    // 2. Disabled (false): both unapproved targets succeed with direct and retrieved ML context.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    for (provider, model) in unapproved {
        let rec = wait_for_result(submit(false, provider, model, retrieval_prompt, "src/dynamic_rag/index.rs"));
        assert_eq!(rec.status, AdHocStatus::Completed, "{provider}/{model}");
        let call = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!((call.provider.as_str(), call.model.as_deref()), (provider, Some(model)));
        assert!(call.prompt.contains("src/Qwen embeddings.rs"));
    }

    // 3. Re-enabled (true) and corrupt toggles.json both fail closed again.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": true}
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    for phase in ["re-enabled", "corrupt"] {
        if phase == "corrupt" {
            fs::write(root.path().join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        }
        for (provider, model) in unapproved {
            let admitted = submit(true, provider, model, "Review Qwen embeddings", "src/view.rs");
            assert_eq!(
                admitted.status, 409,
                "{phase} {provider}/{model}: {}",
                parse_json_body(&admitted)
            );
            assert_eq!(parse_json_body(&admitted)["error"]["code"], "ml_provider_excluded");

            let retrieved = wait_for_result(submit(false, provider, model, retrieval_prompt, "src/view.rs"));
            assert_eq!(retrieved.status, AdHocStatus::Failed, "{phase} {provider}/{model}");
            assert!(
                retrieved.error.as_deref().is_some_and(|e| e.contains("ml_provider_excluded")),
                "{phase} {provider}/{model}: {:?}",
                retrieved.error
            );
        }
    }
    assert!(exec.recorded.lock().unwrap().is_empty());
}

fn assert_helium_rule_effort(
    root: &std::path::Path,
    snap: &Snapshot<'_>,
    cfg: &WebHostConfig,
    exec: &StubPromptExecutor,
) {
    use crate::ad_hoc::{AdHocStatus, AdHocStore, respond_adhoc_collection};
    let adhoc = AdHocStore::new(root);
    let submit = |via: Option<bool>, effort: &str| {
        let mut body = json!({"provider":"auto", "effort":effort, "prompt":"Review Qwen embeddings"});
        if let Some(detached) = via {
            body["ad_hoc"] = json!(detached);
            respond_api_prompt_with_all_stores(
                None, &serde_json::to_vec(&body).unwrap(), snap, Some(cfg), None, None,
                Some(&adhoc), None, fixed_now(),
            )
        } else {
            let req = http_post("/v1/adhoc", &serde_json::to_vec(&body).unwrap(), "");
            let head = crate::http::parse_head(&req).unwrap();
            respond_adhoc_collection(&head, snap, Some(&adhoc), Some(cfg), None, None, fixed_now())
        }
    };
    let endpoints = [Some(false), Some(true), None];
    for via in endpoints {
        let resp = submit(via, "max");
        assert_eq!(resp.status, 400, "{via:?}: {}", parse_json_body(&resp));
        assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_effort");
        assert!(adhoc.list(None, None).unwrap().0.is_empty());
        assert!(exec.recorded.lock().unwrap().is_empty());
    }
    for via in endpoints {
        let resp = submit(via, "auto");
        let body = parse_json_body(&resp);
        if via == Some(false) {
            assert_eq!(resp.status, 200, "{body}");
        } else {
            assert_eq!(resp.status, 202, "{body}");
            let deadline = Instant::now() + Duration::from_secs(5);
            while adhoc.active_workers() > 0 {
                assert!(Instant::now() < deadline, "worker did not finish");
                thread::sleep(Duration::from_millis(10));
            }
            let record = adhoc.get(body["thread"]["id"].as_str().unwrap()).unwrap();
            assert_eq!(record.status, AdHocStatus::Completed);
        }
        let call = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(call.model.as_deref(), Some("gemini-helium"));
        assert_eq!(call.effort.as_deref(), Some("low"), "{via:?}");
    }
}
