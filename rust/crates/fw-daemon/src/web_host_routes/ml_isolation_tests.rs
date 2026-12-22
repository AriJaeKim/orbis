#[test]
fn ml_isolation_auto_prompt_models_paths_and_vision_retries() {
    let uploads = temp_dir("auto-ml-isolation");
    let status = quota_status_with_meters(5.0, 5.0, 20.0, 20.0, 40.0, 40.0, json!({}));
    let providers = json!({
        "claude": {"enabled": true},
        "codex": {"enabled": true},
        "antigravity": {"enabled": true},
        "bonsai": {"enabled": false}
    });
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    for (prompt, path, image, high) in [
        ("Review MLUsage", "src/auth/oauth_token.rs", false, true),
        ("Format the file", "src/dynamic_rag/index.rs", false, false),
        ("Explain the embeddings", "src/view.rs", true, false),
        ("Describe screenshot", "src/LLMUsage.rs", true, false),
        ("Continue earlier work", "src/view.rs", false, false),
    ] {
        let exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(BTreeMap::from([
                ("claude".into(), Ok("must never run".into())),
                (
                    "codex".into(),
                    Err(PromptError::Backend("cli_failed_exit_1".into())),
                ),
                ("antigravity".into(), Ok("retry succeeded".into())),
            ])),
            calls: Mutex::new(Vec::new()),
            supports_local: false,
            vision_providers: vec!["claude", "codex", "antigravity"],
        });
        let cfg = WebHostConfig::new()
            .with_prompt_executor(exec.clone())
            .with_uploads_dir(&uploads);
        let mut payload = json!({
            "provider": "auto", "model": "claude-opus-5-5",
            "prompt": prompt, "touched_paths": [path]
        });
        if prompt == "Continue earlier work" {
            payload["history"] = json!([{"role": "user", "content": "Review Qwen embeddings"}]);
        }
        if image {
            payload["attachments"] = json!([{
                "name": "screen.png", "data_url": "data:image/png;base64,iVBORw0KGgpzaG90"
            }]);
        }
        let req = http_post("/v1/prompt", &serde_json::to_vec(&payload).unwrap(), "");
        let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
        let body = parse_json_body(&resp);
        let calls = exec.calls.lock().unwrap();
        assert_eq!(resp.status, 200, "{prompt}: {body} {calls:?}");
        assert_eq!(
            body["auto_classification"]["is_high_risk"], high,
            "{prompt}: {body}"
        );
        assert_eq!(body["reply"], "retry succeeded", "{prompt}: {calls:?}");
        assert_eq!(
            calls.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
            ["codex", "antigravity"]
        );
        assert_eq!(calls[0].1.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(calls[1].1.as_deref(), Some("gemini-4-neon"));
    }
    let _ = fs::remove_dir_all(uploads);
}

#[test]
fn ml_isolation_explicit_prompt_preserves_paths_and_history() {
    let status = quota_status_with_meters(5.0, 5.0, 20.0, 20.0, 40.0, 40.0, json!({}));
    let providers = json!({"claude": {"enabled": true}});
    let snap = Snapshot { status: &status, providers: &providers };
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
    for field in [
        json!({"prompt":"neural network"}),
        json!({"prompt":"neural networks"}),
        json!({"prompt":"vector database"}),
        json!({"prompt":"vector databases"}),
        json!({"prompt":"embedding"}),
        json!({"prompt":"embeddings"}),
        json!({"prompt":"vector searches"}),
        json!({"touches_ml":true}),
        json!({"prompt_context":"Bonsai quantization"}),
        json!({"task_packet":{"version":1,"task_id":"p","objective":"Inspect","acceptance":["check vLLM"]}}),
    ] {
        let mut payload = json!({"provider":"claude","prompt":"Inspect"});
        payload.as_object_mut().unwrap().extend(field.as_object().unwrap().clone());
        let req = http_post("/v1/prompt", &serde_json::to_vec(&payload).unwrap(), "");
        let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
        assert_eq!(parse_json_body(&resp)["error"]["code"], "claude_ml_context_excluded");
    }
    for (path, history) in [
        ("src/dynamic_rag/index.rs", "Review the view"),
        ("src/view.rs", "Explain Qwen embeddings"),
    ] {
        let payload = json!({
            "provider": "claude", "prompt": "Format the file", "touched_paths": [path],
            "history": [{"role": "user", "content": history}]
        });
        let req = http_post("/v1/prompt", &serde_json::to_vec(&payload).unwrap(), "");
        let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 409, "{path}: {}", parse_json_body(&resp));
        assert_eq!(parse_json_body(&resp)["error"]["code"], "claude_ml_context_excluded");
    }
    assert!(exec.recorded.lock().unwrap().is_empty());
}

#[test]
fn ml_isolation_explicit_adhoc_checks_before_spawn_and_after_retrieval() {
    use crate::ad_hoc::{AdHocStatus, AdHocStore, respond_adhoc_collection};
    use crate::dynamic_rag::{DynamicRagStage, RagHitItem, RagPolicyConfig};

    let dir = temp_dir("adhoc-ml-isolation");
    let store = AdHocStore::new(&dir);
    let status = quota_status_with_meters(5.0, 5.0, 20.0, 20.0, 40.0, 40.0, json!({}));
    let providers = json!({"claude": {"enabled": true}});
    let snap = Snapshot { status: &status, providers: &providers };
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let retriever = StubRagRetrieverForTrace {
        hits: vec![RagHitItem {
            source: "symbol_index".into(),
            path_or_id: "src/view.rs".into(),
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
    let submit = |cfg: &WebHostConfig, via_prompt: bool, prompt: &str, path: &str| {
        let mut payload = json!({
            "provider": "claude", "prompt": prompt, "touched_paths": [path], "mode": "engineer"
        });
        if via_prompt {
            payload["ad_hoc"] = json!(true);
            respond_api_prompt_with_all_stores(
                None, &serde_json::to_vec(&payload).unwrap(), &snap, Some(cfg), None, None,
                Some(&store), None, fixed_now(),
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
    for via_prompt in [false, true] {
        for (prompt, path) in [
            ("Review embeddings", "src/view.rs"),
            ("Format the file", "src/dynamic_rag/index.rs"),
        ] {
            let resp = submit(&cfg, via_prompt, prompt, path);
            assert_eq!(resp.status, 409, "{}", parse_json_body(&resp));
            assert_eq!(parse_json_body(&resp)["error"]["code"], "claude_ml_context_excluded");
        }
    }
    assert_eq!(store.active_workers(), 0);
    assert!(store.list(None, None).unwrap().0.is_empty());

    let prompt = "Explain the architecture spec for web_host_routes.rs";
    for via_prompt in [false, true] {
        let record = wait_for_result(submit(&cfg, via_prompt, prompt, "src/view.rs"));
        assert_eq!(record.status, AdHocStatus::Failed);
        assert!(record.error.unwrap().contains("claude_ml_context_excluded"));
    }
    assert!(exec.recorded.lock().unwrap().is_empty());

    // A disabled guard must allow both the original path and the retrieved context.
    let toggles = ToggleStore::new(&dir);
    let patch = serde_json::from_value(json!({
        "safety_guardrails": {"claude_ml_context_isolation": false}
    })).unwrap();
    toggles.apply_patch(&patch, 1).unwrap();
    cfg.task_routing_toggles = Some(toggles);
    let record = wait_for_result(submit(&cfg, false, prompt, "src/dynamic_rag/index.rs"));
    assert_eq!(record.status, AdHocStatus::Completed);
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].prompt.contains("Review Qwen embeddings"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ml_isolation_interactive_pins_preserve_model_on_prompt_and_restore() {
    use crate::threads::{NewThread, ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    for (provider, model) in [
        ("agy", "gemini-helium"), ("codex", "gpt-6.2-sol"), ("claude", "claude-opus-5-5"),
    ] {
        for restore in [false, true] {
            let root = crate::storage::tests::TempDir::new("interactive-ml");
            let store = ThreadStore::open(root.path()).unwrap();
            let id = "interactive";
            store.create_thread(NewThread {
                id: Some(id.into()), title: "Test".into(), provider: provider.into(),
                model: model.into(), project_id: None,
            }, fixed_now()).unwrap();
            if restore {
                let input: ThreadBookmarkSaveRequest =
                    serde_json::from_value(json!({"summary":"review Qwen embeddings"})).unwrap();
                store.save_bookmark(&ThreadKey::parse(id).unwrap(), input.into(), fixed_now()).unwrap();
            }
            let exec = Arc::new(StubPromptExecutor::new("ok"));
            let mut cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store)))
                .with_prompt_executor(exec.clone());
            cfg.interactive_browser = true;
            let snap = Snapshot {
                status: &json!({}),
                providers: &json!({(provider):{"enabled":true,"models":[model]},
                    "antigravity":{"enabled":true,"models":["gemini-helium"]}}),
            };
            let body = json!({"thread_id":id, "record_in_thread":true,
                "prompt":if restore { "Continue" } else { "Review Qwen embeddings" }});
            let mut body = body;
            if !restore {
                body["provider"] = json!(provider);
                body["model"] = json!(model);
            }
            let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
            let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
            let calls = exec.recorded.lock().unwrap();
            if provider == "claude" {
                assert_eq!(resp.status, 409, "{}", parse_json_body(&resp));
                assert_eq!(parse_json_body(&resp)["error"]["code"], "claude_ml_context_excluded");
                assert!(calls.is_empty());
            } else {
                assert_eq!(resp.status, 200, "{provider} {restore} {}", parse_json_body(&resp));
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].model.as_deref(), Some(model));
                if restore {
                    assert!(calls[0].history.iter().any(|m| m.content.contains("Qwen embeddings")));
                }
            }
        }
    }
}

#[test]
fn ml_isolation_rejected_claude_turn_does_not_poison_next_send() {
    let root = crate::storage::tests::TempDir::new("ml-isolation-thread");
    let store = ThreadStore::open(root.path()).unwrap();
    let thread = store.create_thread(crate::threads::NewThread {
        id: Some("isolated".into()),
        title: "Test".into(),
        provider: "claude".into(),
        model: "claude-sonnet-4-5".into(),
        project_id: None,
    }, fixed_now()).unwrap();
    let store = Arc::new(Mutex::new(store));
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(exec.clone());
    let snap = Snapshot {
        status: &json!({}),
        providers: &json!({"claude": {"enabled": true, "models": ["claude-sonnet-4-5"]}}),
    };
    let send = |prompt: &str| {
        let body = json!({
            "thread_id": thread.id, "record_in_thread": true, "provider": "claude", "prompt": prompt
        });
        let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
        route_with_web_host(&req, &snap, &cfg, None, fixed_now())
    };
    let rejected = send("Explain Qwen embeddings");
    assert_eq!(rejected.status, 409, "{}", parse_json_body(&rejected));
    assert_eq!(parse_json_body(&rejected)["error"]["code"], "claude_ml_context_excluded");
    assert!(store.lock().unwrap().get_thread(&thread.id).unwrap().messages.is_empty());
    let clean = send("Format the file");
    assert_eq!(clean.status, 200, "{}", parse_json_body(&clean));
    assert_eq!(exec.recorded.lock().unwrap().len(), 1);
}

#[test]
fn ml_isolation_recorded_auto_routes_before_history_and_ignores_passive_threads() {
    use crate::threads::{ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    for bookmark in [true, false] {
        let root = crate::storage::tests::TempDir::new("recorded-auto-ml");
        let store = ThreadStore::open(root.path()).unwrap();
        let thread = store.create_thread(crate::threads::NewThread {
            id: Some("restricted".into()), title: "Test".into(), provider: "auto".into(),
            model: "auto".into(), project_id: None,
        }, fixed_now()).unwrap();
        let key = ThreadKey::parse(&thread.id).unwrap();
        if bookmark {
            let input: ThreadBookmarkSaveRequest =
                serde_json::from_value(json!({"summary":"review embeddings"})).unwrap();
            store.save_bookmark(&key, input.into(), fixed_now()).unwrap();
        } else {
            store.patch_thread_profile(&key, serde_json::from_value(
                json!({"bindings":{"ml_claude_excluded":true}})).unwrap(), fixed_now()).unwrap();
        }
        let exec = Arc::new(StubPromptExecutor::new("done"));
        let cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store)))
            .with_prompt_executor(exec.clone());
        let snap = Snapshot {
            status: &quota_status_with_meters(5., 5., 20., 20., 40., 40., json!({})),
            providers: &json!({"claude":{"enabled":true},"codex":{"enabled":true},
                "antigravity":{"enabled":false},"bonsai":{"enabled":false}}),
        };
        for (record, log) in [(false,false), (false,true), (true,false)] {
            let body = json!({"prompt":"Continue", "thread_id":thread.id, "provider":"auto",
                "record_in_thread":record, "log_in_thread":log, "model":"claude-opus-5-5"});
            let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
            let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
            assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
            let calls = exec.recorded.lock().unwrap();
            let call = calls.last().unwrap();
            assert_eq!(call.provider, if record { "codex" } else { "claude" });
            if record { assert_eq!(call.model.as_deref(), Some("gpt-6.3-astra")); }
            assert_eq!(call.history.iter().any(|m| m.content.contains("review embeddings")), record && bookmark);
        }
    }
}

#[test]
fn ml_isolation_inline_auto_rechecks_active_clear_on_second_turn() {
    let root = crate::storage::tests::TempDir::new("inline-ml-clear");
    let store = ThreadStore::open(root.path()).unwrap();
    let thread = store.create_thread(crate::threads::NewThread {
        id: Some("inline".into()), title: "Test".into(), provider: "auto".into(),
        model: "auto".into(), project_id: None,
    }, fixed_now()).unwrap();
    let (_, thread) = store.append_message(&thread.id, crate::threads::NewMessage {
        id: None, role: "assistant".into(), content: "ready".into(), partial: false, finish_reason: None,
    }, fixed_now()).unwrap();
    let bundle = store.commit_auto_clear(thread.plan_clear("review embeddings", fixed_now()).unwrap()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("done"));
    let store = Arc::new(Mutex::new(store));
    let cfg = WebHostConfig::new().with_prompt_threads(store.clone()).with_prompt_executor(exec.clone());
    let snap = Snapshot {
        status: &quota_status_with_meters(5., 5., 20., 20., 40., 40., json!({})),
        providers: &json!({"claude":{"enabled":true},"codex":{"enabled":true},
            "antigravity":{"enabled":false},"bonsai":{"enabled":false}}),
    };
    for prompt in ["Continue", "Check again"] {
        let body = json!({"prompt":prompt, "thread_id":thread.id, "provider":"auto",
            "record_in_thread":true, "model":"claude-opus-5-5"});
        let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
        let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
        let calls = exec.recorded.lock().unwrap();
        let call = calls.last().unwrap();
        assert_eq!(call.provider, "codex");
        assert_eq!(call.model.as_deref(), Some("gpt-6.3-astra"));
        assert!(call.history.iter().any(|m| m.verified_handoff && m.content.contains("review embeddings")));
        let key = crate::threads::ThreadKey::parse(&thread.id).unwrap();
        let profile = store.lock().unwrap().thread_profile(&key).unwrap();
        assert_eq!(profile.runtime.restored_bookmark_sha.as_ref(), Some(&bundle.content_sha256));
    }
}

#[test]
fn recorded_restore_trims_optional_turns_after_image_reservation() {
    use crate::threads::{NewMessage, ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    let root = crate::storage::tests::TempDir::new("recorded-image-restore");
    let store = ThreadStore::open(root.path()).unwrap();
    let id = crate::threads::MAIN_CONSOLE_THREAD_ID;
    let key = ThreadKey::parse(id).unwrap();
    store.set_context_policy(crate::context_policy::ContextPolicy {
        auto_clear_enabled: false, auto_compact_enabled: false, auto_restore_enabled: true,
        context_window_k_tokens: Some(20), auto_select_window: Some(false), ..Default::default()
    }).unwrap();
    for content in ["x".repeat(3000), "latest".into()] {
        store.append_message(id, NewMessage {
            id: None, role: "assistant".into(), content, finish_reason: None, partial: false,
        }, fixed_now()).unwrap();
    }
    let input: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":"saved progress"})).unwrap();
    store.save_bookmark(&key, input.into(), fixed_now()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("done"));
    let cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store.clone())))
        .with_prompt_executor(exec.clone()).with_uploads_dir(root.path());
    let snap = Snapshot {
        status: &quota_status_with_meters(5., 5., 20., 20., 40., 40., json!({})),
        providers: &json!({"codex":{"enabled":true}}),
    };
    let body = json!({"prompt":"Continue","thread_id":id,"record_in_thread":true,
        "provider":"codex","model":"gpt-6.3-astra",
        "attachments":[{"name":"screen.png","data_url":"data:image/png;base64,iVBORw0KGgpzaG90"}]});
    let raw = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
    let result = route_with_web_host(&raw, &snap, &cfg, None, fixed_now());
    assert_eq!(result.status, 200, "{}", parse_json_body(&result));
    let calls = exec.recorded.lock().unwrap();
    let req = &calls[0];
    assert_eq!(req.attachments.len(), 1);
    assert!(req.history.iter().any(|m| m.verified_handoff && m.content.contains("saved progress")));
    assert!(req.history.iter().any(|m| m.content == "latest"));
    assert!(!req.history.iter().any(|m| m.content.contains("xxxx")), "{:?} {:?}", req.model, req.history);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_some());
}

#[test]
fn ml_isolation_inline_auto_promotes_retained_pin_before_recording() {
    use crate::threads::{NewMessage, ThreadKey, bookmark::ThreadBookmarkSaveRequest};
    let root = crate::storage::tests::TempDir::new("late-model-restore");
    let store = ThreadStore::open(root.path()).unwrap();
    let id = "late";
    store.create_thread(crate::threads::NewThread {
        id: Some(id.into()), title: "Test".into(), provider: "auto".into(),
        model: "auto".into(), project_id: None,
    }, fixed_now()).unwrap();
    let key = ThreadKey::parse(id).unwrap();
    let input: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"saved progress ".repeat(180)})).unwrap();
    store.save_bookmark(&key, input.into(), fixed_now()).unwrap();
    // The pin is outside recent history. Placement must still see it before recording.
    for (content, pinned) in [("review embeddings".into(), true), ("notes ".repeat(2200), false)] {
        store.append_message_with_metadata(id, NewMessage {
            id: None, role: "assistant".into(), content, partial: false, finish_reason: None,
        }, Some(json!({"pinned":pinned})), fixed_now()).unwrap();
    }
    store.registry.ingest_discovered_models("codex", [("gpt-6.3-astra", crate::model_registry::Capabilities {
        context_window_tokens: Some(4096), ..Default::default()
    })], fixed_now()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("done"));
    let cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store.clone())))
        .with_prompt_executor(exec.clone());
    let snap = Snapshot {
        status: &quota_status_with_meters(60., 60., 5., 5., 40., 40., json!({})),
        providers: &json!({"codex":{"enabled":true},"antigravity":{"enabled":false},"bonsai":{"enabled":false}}),
    };
    let body = json!({"prompt":"Continue","thread_id":id,"provider":"auto",
        "record_in_thread":true,"model":"gpt-6.2-sol"});
    let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
    let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 413, "{}", parse_json_body(&resp));
    assert!(exec.recorded.lock().unwrap().is_empty());
    // Early placement now rejects the small target before appending the prompt.
    assert_eq!(store.get_thread(id).unwrap().messages.len(), 2);
    assert!(store.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
}

#[test]
fn recorded_restore_frozen_packet_preserves_pins_and_handoff_before_optional_history() {
    let root = crate::storage::tests::TempDir::new("frozen-protected");
    let mut config = WebHostConfig::new();
    config.frozen_context = Some(crate::frozen_context::Store::new(
        crate::project_rules::Source(root.path().into(), Default::default()),
    ));
    let mut request = ResolvedPromptRequest {
        provider: "codex".into(), model: None, prompt: "next".into(), project: None,
        attachments: vec![], prompt_id: None, effort: None, permission_mode: None, agy_mode: Default::default(),
        history: vec![
            ChatMessage { verified_handoff: true, ..ChatMessage::assistant("handoff") },
            ChatMessage { pinned: true, ..ChatMessage::user("pin") },
            ChatMessage::assistant("x".repeat(22 * 1024)),
            ChatMessage::assistant("latest"),
        ],
    };
    routine::assemble(config.frozen_context.as_ref().unwrap(), &mut Default::default(),
        &mut request, "next", Some("test")).unwrap();
    let history = &request.history;
    assert_eq!(history.len(), 3);
    assert!(history[0].verified_handoff && history[1].pinned);
    assert_eq!(history[2].content, "latest");
}

#[test]
fn ml_isolation_project_auto_and_override_promote_but_headless_pins_fail() {
    let root = crate::storage::tests::TempDir::new("ml-project");
    fs::write(root.path().join("projects.json"), r#"[{"id":"demo","name":"Demo","providers":["codex"]}]"#).unwrap();
    let store = ThreadStore::open(root.path()).unwrap();
    store.create_thread(crate::threads::NewThread {
        id: Some("override".into()), title: "Test".into(), provider: "agy".into(),
        model: "gemini-helium".into(), project_id: Some("demo".into()),
    }, fixed_now()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new().with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let snap = Snapshot {
        status: &quota_status_with_meters(5., 5., 20., 20., 40., 40., json!({})),
        providers: &json!({"codex":{"enabled":true},"antigravity":{"enabled":true}}),
    };
    let mut cfg = cfg;
    cfg.interactive_browser = true;
    for provider in ["", "   ", "agy", "codex"] {
        let mut body = json!({"project":"demo","provider":provider,"model":"gpt-6.2-sol","prompt":"Review Qwen embeddings"});
        if provider == "agy" {
            body["thread_id"] = json!("override");
            body["record_in_thread"] = json!(true);
        }
        let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
        let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
        if provider == "codex" {
            assert_eq!(parse_json_body(&resp)["error"]["code"], "ml_provider_excluded");
        } else {
            assert_eq!(resp.status, 200, "{provider}: {}", parse_json_body(&resp));
        }
    }
    fs::write(root.path().join("projects.json"), json!([{
        "id":"demo", "orchestrator_thread_id":"override",
        "target":{"provider":"codex","model":"gpt-6.2-sol"}
    }]).to_string()).unwrap();
    let body = json!({"thread_id":"override","record_in_thread":true,"provider":"agy",
        "model":"gemini-helium","prompt":"Review Qwen embeddings"});
    let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
    let resp = route_with_web_host(&req, &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls.iter().all(|r| r.provider == "codex" && r.model.as_deref() == Some("gpt-6.3-astra")));
}

#[test]
fn ml_flagged_thread_allows_gemini_helium_and_honors_disabled_isolation_toggle() {
    use crate::threads::{NewThread, ThreadKey};

    let root = crate::storage::tests::TempDir::new("helium-toggle-prompt");
    let store = ThreadStore::open(root.path()).unwrap();
    for (id, provider, model) in [
        ("helium-thread", "agy", "gemini-helium"),
        ("claude-thread", "claude", "claude-opus-5-5"),
        ("codex-sol-thread", "codex", "gpt-6.2-sol"),
    ] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: "Failed link sends".into(),
                    provider: provider.into(),
                    model: model.into(),
                    project_id: None,
                },
                fixed_now(),
            )
            .unwrap();
        let key = ThreadKey::parse(id).unwrap();
        store
            .patch_thread_profile(
                &key,
                serde_json::from_value(json!({"bindings":{"ml_claude_excluded":true}})).unwrap(),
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
    let snap = Snapshot {
        status: &json!({}),
        providers: &json!({
            "antigravity": {"enabled": true, "models": ["gemini-helium"]},
            "claude": {"enabled": true, "models": ["claude-opus-5-5"]},
            "codex": {"enabled": true, "models": ["gpt-6.2-sol"]}
        }),
    };
    let send = |cfg: &WebHostConfig, id: &str, provider: &str, model: &str| {
        let body = json!({
            "thread_id": id,
            "record_in_thread": true,
            "provider": provider,
            "model": model,
            "prompt": "Look into the failed link sends"
        });
        let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
        route_with_web_host(&req, &snap, cfg, None, fixed_now())
    };

    // Default (claude_ml_context_isolation = true): Gemini Helium succeeds even without
    // interactive_browser; Claude and non-ML Codex are rejected.
    let ok_helium = send(&cfg, "helium-thread", "agy", "gemini-helium");
    assert_eq!(ok_helium.status, 200, "{}", parse_json_body(&ok_helium));

    let blocked_claude = send(&cfg, "claude-thread", "claude", "claude-opus-5-5");
    assert_eq!(blocked_claude.status, 409, "{}", parse_json_body(&blocked_claude));
    assert_eq!(
        parse_json_body(&blocked_claude)["error"]["code"],
        "claude_ml_context_excluded"
    );

    let blocked_codex = send(&cfg, "codex-sol-thread", "codex", "gpt-6.2-sol");
    assert_eq!(blocked_codex.status, 409, "{}", parse_json_body(&blocked_codex));
    assert_eq!(parse_json_body(&blocked_codex)["error"]["code"], "ml_provider_excluded");

    // When safety_guardrails.claude_ml_context_isolation = false, none of them reject.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            1,
        )
        .unwrap();
    for (id, provider, model) in [
        ("helium-thread", "agy", "gemini-helium"),
        ("claude-thread", "claude", "claude-opus-5-5"),
        ("codex-sol-thread", "codex", "gpt-6.2-sol"),
    ] {
        let resp = send(&cfg, id, provider, model);
        assert_eq!(resp.status, 200, "{id}: {}", parse_json_body(&resp));
    }

    // Re-enabling isolation or corrupting toggles.json must fail closed with 409 on /v1/prompt
    // while continuing to allow gemini-helium.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({"safety_guardrails": {"claude_ml_context_isolation": true}})).unwrap(),
            2,
        )
        .unwrap();
    for phase in ["re-enabled", "corrupt"] {
        if phase == "corrupt" {
            fs::write(root.path().join(crate::toggles::TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        }
        let ok_helium = send(&cfg, "helium-thread", "agy", "gemini-helium");
        assert_eq!(ok_helium.status, 200, "{phase}: {}", parse_json_body(&ok_helium));
        let blocked_claude = send(&cfg, "claude-thread", "claude", "claude-opus-5-5");
        assert_eq!(blocked_claude.status, 409, "{phase}: {}", parse_json_body(&blocked_claude));
        assert_eq!(parse_json_body(&blocked_claude)["error"]["code"], "claude_ml_context_excluded");
        let blocked_codex = send(&cfg, "codex-sol-thread", "codex", "gpt-6.2-sol");
        assert_eq!(blocked_codex.status, 409, "{phase}: {}", parse_json_body(&blocked_codex));
        assert_eq!(parse_json_body(&blocked_codex)["error"]["code"], "ml_provider_excluded");
    }
}

#[test]
fn ml_isolation_auto_saved_route_task_rule_and_fallback_preserve_gemini_helium() {
    use crate::threads::NewThread;

    let root = crate::storage::tests::TempDir::new("helium-auto-routes");
    fs::write(
        root.path().join("projects.json"),
        json!([{"id": "agy-proj", "providers": ["agy"]}, {"id": "codex-proj", "providers": ["codex"]}]).to_string(),
    )
    .unwrap();
    let store = ThreadStore::open(root.path()).unwrap();
    for (id, provider, model, project_id) in [
        ("saved-helium", "agy", "gemini-helium", Some("agy-proj")),
        ("saved-sol", "codex", "gpt-6.2-sol", Some("codex-proj")),
    ] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()), title: id.into(), provider: provider.into(),
                    model: model.into(), project_id: project_id.map(str::to_owned),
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
    let status = quota_status_with_meters(5.0, 5.0, 20.0, 20.0, 40.0, 40.0, json!({}));
    let providers = json!({
        "claude": {"enabled": true}, "codex": {"enabled": true},
        "antigravity": {"enabled": true}, "bonsai": {"enabled": false}
    });
    let snap = Snapshot { status: &status, providers: &providers };

    // 1. Auto prompt with explicit model=gemini-helium keeps gemini-helium on ML prompts.
    let auto_body = json!({"provider": "auto", "model": "gemini-helium", "prompt": "Review Qwen embeddings"});
    let resp = route_with_web_host(&http_post("/v1/prompt", &serde_json::to_vec(&auto_body).unwrap(), ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!((call.provider.as_str(), call.model.as_deref()), ("gemini", Some("gemini-helium")));

    // 2. Saved project-assigned (agy, gemini-helium) route on Auto is preserved on ML prompts.
    let saved_body = json!({"thread_id": "saved-helium", "record_in_thread": true, "provider": "auto", "prompt": "Review Qwen embeddings"});
    let resp = route_with_web_host(&http_post("/v1/prompt", &serde_json::to_vec(&saved_body).unwrap(), ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    assert_eq!(exec.recorded.lock().unwrap().pop().unwrap().model.as_deref(), Some("gemini-helium"));

    // 3. Task rule pinned to gemini-helium preserves gemini-helium on ML Auto prompts.
    let helium_rule: AutoRoutingRule = serde_json::from_value(json!({
        "id": "ml-helium", "label": "ML Helium", "match_keywords": ["embeddings"],
        "tier": "light", "model": "gemini-helium", "effort": "low", "enabled": true
    }))
    .unwrap();
    let mut rules = vec![helium_rule.clone()];
    rules.extend(crate::auto_task_routing::default_rules());
    toggles.apply_patch(&serde_json::from_value(json!({"auto_routing_rules": rules})).unwrap(), 1).unwrap();
    let rule_body = json!({"provider": "auto", "prompt": "Review Qwen embeddings"});
    let resp = route_with_web_host(&http_post("/v1/prompt", &serde_json::to_vec(&rule_body).unwrap(), ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!((call.provider.as_str(), call.model.as_deref()), ("antigravity", Some("gemini-helium")));

    let invalid = json!({"provider":"auto", "ad_hoc":false, "effort":"max", "prompt":"Review Qwen embeddings"});
    let resp = route_with_web_host(&http_post("/v1/prompt", &serde_json::to_vec(&invalid).unwrap(), ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 400, "{}", parse_json_body(&resp));
    assert_eq!(parse_json_body(&resp)["error"]["code"], "invalid_effort");
    assert!(exec.recorded.lock().unwrap().is_empty());

    // 4. Auto fallback preserves task-rule gemini-helium when codex fails on ML context.
    let fb_exec = SequencedFallbackExecutor {
        outcomes: Mutex::new(BTreeMap::from([
            ("codex".into(), Err(PromptError::Backend("cli_failed_exit_1".into()))),
            ("antigravity".into(), Ok("helium fallback ok".into())),
        ])),
        calls: Mutex::new(Vec::new()),
        supports_local: false,
        vision_providers: vec![],
    };
    let mut ml_policy = AutoRoutePolicy::default();
    ml_policy.set_task_context("Review Qwen embeddings", &[]);
    let initial = ResolvedPromptRequest {
        provider: "codex".into(), model: Some("gpt-6.3-astra".into()),
        prompt: "Review Qwen embeddings".into(), project: None, attachments: vec![],
        prompt_id: None, effort: Some("low".into()), permission_mode: None,
        agy_mode: Default::default(), history: vec![],
    };
    let fb_res = auto_fallback::dispatch_auto(
        &fb_exec, &initial, None,
        auto_fallback::AutoFallbackContext {
            restore: None, status: status.clone(), providers: providers.clone(),
            policy: ml_policy.clone(), cloud_risk: RiskLevel::Medium, has_image: false,
            local_auto_fallback: false, scheduled_auto: false, requested_model: None,
            task_rule: Some(helium_rule), toggles: None, now: fixed_now(),
        },
        &mut || {},
    )
    .unwrap_or_else(|e| panic!("fallback failed: {:?}", e.error));
    assert_eq!(fb_res.output.reply, "helium fallback ok");
    assert_eq!(*fb_exec.calls.lock().unwrap(), vec![
        ("codex".into(), Some("gpt-6.3-astra".into())),
        ("antigravity".into(), Some("gemini-helium".into())),
    ]);

    // 5. With claude_ml_context_isolation = false, Auto, project saved route, and fallback
    //    preserve non-ML models without overwriting to ml_model defaults.
    toggles
        .apply_patch(
            &serde_json::from_value(json!({
                "auto_routing_rules": crate::auto_task_routing::default_rules(),
                "safety_guardrails": {"claude_ml_context_isolation": false}
            }))
            .unwrap(),
            2,
        )
        .unwrap();
    for body in [
        json!({"provider": "auto", "model": "gpt-6.2-sol", "prompt": "Review Qwen embeddings"}),
        json!({"thread_id": "saved-sol", "record_in_thread": true, "provider": "auto", "prompt": "Review Qwen embeddings"}),
    ] {
        let resp = route_with_web_host(&http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
        let call = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!((call.provider.as_str(), call.model.as_deref()), ("codex", Some("gpt-6.2-sol")));
    }
    let disabled_exec = SequencedFallbackExecutor {
        outcomes: Mutex::new(BTreeMap::from([("codex".into(), Ok("sol ok".into()))])),
        calls: Mutex::new(Vec::new()), supports_local: false, vision_providers: vec![],
    };
    let mut disabled_policy = ml_policy;
    disabled_policy.claude_ml_context_isolation = false;
    let sol_req = ResolvedPromptRequest { model: Some("gpt-6.2-sol".into()), ..initial };
    auto_fallback::dispatch_auto(
        &disabled_exec, &sol_req, None,
        auto_fallback::AutoFallbackContext {
            restore: None, status, providers, policy: disabled_policy,
            cloud_risk: RiskLevel::Medium, has_image: false, local_auto_fallback: false,
            scheduled_auto: false, requested_model: Some("gpt-6.2-sol".into()),
            task_rule: None, toggles: None, now: fixed_now(),
        },
        &mut || {},
    )
    .unwrap_or_else(|e| panic!("disabled fallback failed: {:?}", e.error));
    assert_eq!(*disabled_exec.calls.lock().unwrap(), vec![("codex".into(), Some("gpt-6.2-sol".into()))]);
}

include!("ml_isolation_toggle_tests.rs");
