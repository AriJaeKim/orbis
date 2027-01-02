use super::*;
use crate::threads::{NewThread, ThreadKey};

#[test]
fn auto_prompt_honors_native_thread_saved_model_and_enforces_ml_isolation() {
    let root = temp_dir("auto-saved-model");
    let store = ThreadStore::open(&root).unwrap();
    let id = "link-investigation-triage";
    store.create_thread(NewThread {
        id: Some(id.into()), title: "Links".into(),
        provider: "agy".into(), model: "gemini-helium".into(), project_id: None,
    }, fixed_now()).unwrap();
    let ml_claude = "ml-claude-thread";
    store.create_thread(NewThread {
        id: Some(ml_claude.into()), title: "ML Audit".into(),
        provider: "claude".into(), model: "claude-opus-5-5".into(), project_id: None,
    }, fixed_now()).unwrap();
    store.patch_thread_profile(
        &ThreadKey::parse(ml_claude).unwrap(),
        serde_json::from_value(json!({"bindings": {"ml_claude_excluded": true}})).unwrap(),
        fixed_now(),
    ).unwrap();
    let store = Arc::new(Mutex::new(store));
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot { status: &status.clone().into(), providers: &providers };

    // 1. Composer on Auto honors saved agy / gemini-helium (not gemini-4-neon).
    let body = json!({
        "thread_id": id, "log_in_thread": true, "provider": "auto", "prompt": "Summarize links"
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(req.provider, "agy");
    assert_eq!(req.model.as_deref(), Some("gemini-helium"));

    // 2. Explicit composer override still wins over saved thread model.
    let override_body = json!({
        "thread_id": id, "log_in_thread": true, "provider": "codex",
        "model": "gpt-6.3-astra", "prompt": "Summarize links"
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", override_body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(req.provider, "codex");
    assert_eq!(req.model.as_deref(), Some("gpt-6.3-astra"));

    // 3. Disabled saved provider respects provider availability (does not force disabled agy).
    let mut disabled_providers = providers.clone();
    disabled_providers["antigravity"]["enabled"] = json!(false);
    let disabled_snap = Snapshot {
        status: &status.into(),
        providers: &disabled_providers,
    };
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &disabled_snap, &cfg, None, fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_ne!(req.provider, "agy");
    assert_ne!(req.provider, "antigravity");

    // 4. Managed policy denying saved provider still fails closed with 403.
    let deny_policy = unique_temp_policy_path("deny-agy-saved");
    fs::write(&deny_policy, json!({
        "schema_version": 1, "organization": "Org", "limits": { "denied_providers": ["antigravity"] }
    }).to_string()).unwrap();
    let deny_cfg = WebHostConfig::new()
        .with_managed_policy_path(deny_policy)
        .with_prompt_threads(store)
        .with_prompt_executor(exec.clone());
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap, &deny_cfg, None, fixed_now(),
    );
    assert_eq!(resp.status, 403, "{}", parse_json_body(&resp));
    assert_eq!(parse_json_body(&resp)["error"]["code"], crate::managed::DENIED);

    // 5. Claude saved on an ML thread with provider: auto is STILL hard-blocked (409).
    let claude_auto = json!({
        "thread_id": ml_claude, "log_in_thread": true, "provider": "auto", "prompt": "Continue"
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", claude_auto.to_string().as_bytes(), ""),
        &snap, &cfg, None, fixed_now(),
    );
    assert_eq!(resp.status, 409, "{}", parse_json_body(&resp));
    assert_eq!(parse_json_body(&resp)["error"]["code"], "claude_ml_context_excluded");
    assert!(exec.recorded.lock().unwrap().is_empty());
}

#[test]
fn auto_prompt_never_bypasses_ml_target_policy_with_saved_route() {
    let root = temp_dir("auto-ml-target-policy");
    let store = ThreadStore::open(&root).unwrap();
    for (id, provider, model) in [
        ("agy-helium", "agy", "gemini-helium"),
        ("bonsai-local", "bonsai", "bonsai-2.5-27b"),
        ("codex-sol", "codex", "gpt-6.2-sol"),
        ("agy-neon", "agy", "gemini-4-neon"),
    ] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: "Work".into(),
                    provider: provider.into(),
                    model: model.into(),
                    project_id: None,
                },
                fixed_now(),
            )
            .unwrap();
    }
    let key = ThreadKey::parse("agy-helium").unwrap();
    store
        .patch_thread_profile(
            &key,
            serde_json::from_value(json!({"bindings": {"ml_claude_excluded": true}})).unwrap(),
            fixed_now(),
        )
        .unwrap();

    let store = Arc::new(Mutex::new(store));
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(store)
        .with_prompt_executor(exec.clone());
    cfg.interactive_browser = true;
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot { status: &status.into(), providers: &providers };

    for (id, prompt) in [
        ("agy-helium", "Continue"),
        ("agy-helium", "Review Qwen embeddings"),
        ("bonsai-local", "Review Qwen embeddings"),
        ("codex-sol", "Review Qwen embeddings"),
    ] {
        let body = json!({
            "thread_id": id, "log_in_thread": true, "provider": "auto", "prompt": prompt
        });
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &snap, &cfg, None, fixed_now(),
        );
        assert_eq!(resp.status, 200, "{id}: {}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert!(crate::runner::targets::ml_target(&req.provider, req.model.as_deref().unwrap_or("")));
    }

    // An allowed ML target (agy / gemini-4-neon) is still honored on ML prompts.
    let allowed = json!({
        "thread_id": "agy-neon", "log_in_thread": true, "provider": "auto",
        "prompt": "Review Qwen embeddings"
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", allowed.to_string().as_bytes(), ""),
        &snap, &cfg, None, fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(req.provider, "agy");
    assert_eq!(req.model.as_deref(), Some("gemini-4-neon"));
}

#[test]
fn auto_prompt_rejects_denylisted_saved_model_with_400() {
    let root = temp_dir("auto-forbidden-saved-model");
    let store = ThreadStore::open(&root).unwrap();
    let denied = FORBIDDEN_MODELS[0];
    store.create_thread(NewThread {
        id: Some("denied-chat".into()), title: "Denied".into(),
        provider: "agy".into(), model: denied.into(), project_id: None,
    }, fixed_now()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let body = json!({
        "thread_id": "denied-chat", "log_in_thread": true,
        "provider": "auto", "prompt": "Summarize changes"
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 400, "{}", parse_json_body(&resp));
    assert_eq!(parse_json_body(&resp)["error"]["code"], "forbidden_model");
    assert!(exec.recorded.lock().unwrap().is_empty());
}

#[test]
fn auto_prompt_saved_route_respects_holds_corrupt_toggles_and_quota_caps() {
    let root = temp_dir("auto-saved-gates");
    let store = ThreadStore::open(&root).unwrap();
    let id = "agy-chat";
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Links".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: None,
            },
            fixed_now(),
        )
        .unwrap();
    let store = Arc::new(Mutex::new(store));
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let (base_status, providers) = cloud_snapshot_for_test()().unwrap();
    let body = json!({
        "thread_id": id, "log_in_thread": true, "provider": "auto", "prompt": "Summarize links"
    });

    // 1. Explicit provider hold via status pacing modes falls back to Auto.
    let mut held_status = base_status.clone();
    held_status["provider_pacing_modes"] = json!({"antigravity": "hold"});
    let cfg = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(exec.clone());
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &Snapshot {
            status: &held_status.clone().into(),
            providers: &providers,
        },
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_ne!(req.provider, "agy");
    assert_ne!(req.provider, "antigravity");

    // 2. Corrupt ToggleStore fails closed and never promotes saved_thread_route.
    let toggle_path = root.join("toggles.json");
    fs::write(&toggle_path, b"{corrupt").unwrap();
    let mut corrupt_cfg = WebHostConfig::new()
        .with_prompt_threads(store)
        .with_prompt_executor(exec.clone());
    corrupt_cfg.task_routing_toggles = Some(ToggleStore::new(&root));
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &Snapshot {
            status: &base_status.clone().into(),
            providers: &providers,
        },
        &corrupt_cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 503, "{}", parse_json_body(&resp));
    assert_eq!(
        parse_json_body(&resp)["error"]["code"],
        "auto_routing_unavailable"
    );
    assert!(exec.recorded.lock().unwrap().is_empty());

    // 3. Quota-exhausted / capped saved provider falls back to Auto.
    for capped_status in [
        quota_status_with_meters(10.0, 10.0, 20.0, 15.0, 90.0, 90.0, json!({})),
        {
            let mut s = base_status;
            s["meters"]["antigravity"]["limit_reached"] = json!(true);
            s
        },
    ] {
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &Snapshot {
                status: &capped_status.into(),
                providers: &providers,
            },
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_ne!(req.provider, "agy");
        assert_ne!(req.provider, "antigravity");
    }
}

#[test]
fn auto_prompt_agy_vision_retains_saved_target_and_respects_executor_vision() {
    let root = temp_dir("auto-agy-vision");
    let store = ThreadStore::open(&root).unwrap();
    let id = "agy-vision";
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Screenshots".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: None,
            },
            fixed_now(),
        )
        .unwrap();
    let store = Arc::new(Mutex::new(store));
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let body = json!({
        "thread_id": id,
        "log_in_thread": true,
        "provider": "auto",
        "prompt": "Describe this screenshot",
        "attachments": [{"name": "screen.png", "mime_type": "image/png", "data_url": "data:image/png;base64,iVBORw0KGgo="}]
    });

    // 1. Antigravity vision-capable executor keeps saved agy / gemini-helium target.
    let uploads = temp_dir("auto-agy-vision-uploads");
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(exec.clone())
        .with_uploads_dir(&uploads);
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(req.provider, "agy");
    assert_eq!(req.model.as_deref(), Some("gemini-helium"));

    // 2. When executor lacks antigravity/gemini vision, Auto falls back to an available vision provider.
    let codex_only = Arc::new(SequencedFallbackExecutor {
        outcomes: Mutex::new(BTreeMap::from([("codex".into(), Ok("ok".into()))])),
        calls: Mutex::new(vec![]),
        supports_local: false,
        vision_providers: vec!["codex"],
    });
    let cfg2 = WebHostConfig::new()
        .with_prompt_threads(store)
        .with_prompt_executor(codex_only.clone())
        .with_uploads_dir(&uploads);
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap,
        &cfg2,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let calls = codex_only.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "codex");
    let _ = fs::remove_dir_all(uploads);
}

#[test]
fn auto_prompt_respects_project_lead_control_and_thread_project_assignment() {
    let root = temp_dir("auto-project-lead");
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("lead-chat".into()),
                title: "Lead".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: None,
            },
            fixed_now(),
        )
        .unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("member-chat".into()),
                title: "Member".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: Some("codex-only".into()),
            },
            fixed_now(),
        )
        .unwrap();
    fs::write(
        root.join("projects.json"),
        json!([
            { "id": "lead-proj", "orchestrator_thread_id": "lead-chat", "target": { "provider": "codex" } },
            { "id": "codex-only", "providers": ["codex"] }
        ])
        .to_string(),
    )
    .unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    for id in ["lead-chat", "member-chat"] {
        let body = json!({
            "thread_id": id, "log_in_thread": true, "provider": "auto", "prompt": "Summarize status"
        });
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200, "{id}: {}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.provider, "codex", "{id}");
        assert_ne!(req.model.as_deref(), Some("gemini-helium"), "{id}");
    }
}

#[test]
fn auto_prompt_persisted_thread_project_overrides_conflicting_request_project() {
    let root = temp_dir("auto-project-precedence");
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("member-chat".into()),
                title: "Member".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: Some("codex-only".into()),
            },
            fixed_now(),
        )
        .unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("lead-chat".into()),
                title: "Lead".into(),
                provider: "agy".into(),
                model: "gemini-helium".into(),
                project_id: None,
            },
            fixed_now(),
        )
        .unwrap();
    fs::write(
        root.join("projects.json"),
        json!([
            { "id": "codex-only", "providers": ["codex"] },
            { "id": "agy-only", "providers": ["agy"] },
            { "id": "lead-proj", "orchestrator_thread_id": "lead-chat", "providers": ["codex"], "target": { "provider": "codex" } }
        ])
        .to_string(),
    )
    .unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    for (id, expected_project) in [("member-chat", "codex-only"), ("lead-chat", "lead-proj")] {
        let body = json!({
            "thread_id": id,
            "log_in_thread": true,
            "project": "agy-only",
            "provider": "auto",
            "prompt": "Summarize status"
        });
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200, "{id}: {}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.provider, "codex", "{id}");
        assert_ne!(req.model.as_deref(), Some("gemini-helium"), "{id}");
        assert_eq!(req.project.as_deref(), Some(expected_project), "{id}");
    }
}

#[test]
fn auto_prompt_project_controlled_lead_applies_non_first_target_provider_model_and_effort() {
    let root = temp_dir("auto-project-lead-target");
    let store = ThreadStore::open(&root).unwrap();
    for id in ["target-lead", "orch-lead"] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: "Lead".into(),
                    provider: "agy".into(),
                    model: "gemini-helium".into(),
                    project_id: None,
                },
                fixed_now(),
            )
            .unwrap();
    }
    fs::write(
        root.join("projects.json"),
        json!([
            {
                "id": "multi-target",
                "orchestrator_thread_id": "target-lead",
                "providers": ["claude", "codex"],
                "target": {
                    "provider": "codex",
                    "model": "gpt-6.3-astra",
                    "effort": "high"
                }
            },
            {
                "id": "multi-orch",
                "orchestrator_thread_id": "orch-lead",
                "providers": ["claude", "codex"],
                "orchestrator": "codex"
            }
        ])
        .to_string(),
    )
    .unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    let body = json!({
        "thread_id": "target-lead",
        "log_in_thread": true,
        "provider": "auto",
        "prompt": "Summarize status"
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(req.provider, "codex");
    assert_eq!(req.model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(req.effort.as_deref(), Some("high"));

    let orch_body = json!({
        "thread_id": "orch-lead",
        "log_in_thread": true,
        "provider": "auto",
        "prompt": "Summarize status"
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", orch_body.to_string().as_bytes(), ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(req.provider, "codex");
    assert_ne!(req.model.as_deref(), Some("gemini-helium"));
}

#[test]
fn auto_prompt_fails_closed_on_ambiguous_lead_and_corrupt_native_thread() {
    let root = temp_dir("auto-thread-fail-closed");
    let store = ThreadStore::open(&root).unwrap();
    store.create_thread(NewThread {
        id: Some("conflict-chat".into()), title: "Conflict".into(),
        provider: "agy".into(), model: "gemini-helium".into(), project_id: None,
    }, fixed_now()).unwrap();
    fs::write(root.join("projects.json"), json!([
        { "id": "proj-a", "orchestrator_thread_id": "conflict-chat", "providers": ["codex"] },
        { "id": "proj-b", "orchestrator_thread_id": "conflict-chat", "providers": ["codex"] },
        { "id": "agy-only", "providers": ["agy"] }
    ]).to_string()).unwrap();
    fs::write(store.threads_dir().join("corrupt-chat.json"), b"{corrupt").unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot { status: &status.into(), providers: &providers };

    // Ambiguous lead appointment and corrupt native thread state fail closed (no fallback to req.project).
    for id in ["conflict-chat", "corrupt-chat"] {
        let body = json!({
            "thread_id": id, "log_in_thread": true, "project": "agy-only",
            "provider": "auto", "prompt": "Summarize status"
        });
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &snap, &cfg, None, fixed_now(),
        );
        assert_eq!(resp.status, 500, "{id}: {}", parse_json_body(&resp));
        assert_eq!(parse_json_body(&resp)["error"]["code"], "thread_read_failed");
        assert!(exec.recorded.lock().unwrap().is_empty(), "{id}");
    }

    // Missing native thread and external T3 thread ID still fall through to caller req.project.
    for id in ["missing-chat", "t3:external"] {
        let body = json!({
            "thread_id": id, "log_in_thread": true, "project": "agy-only",
            "provider": "auto", "prompt": "Summarize status"
        });
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &snap, &cfg, None, fixed_now(),
        );
        assert_eq!(resp.status, 200, "{id}: {}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.project.as_deref(), Some("agy-only"), "{id}");
        assert_eq!(req.provider, "gemini", "{id}");
    }
}

#[test]
fn auto_prompt_enforces_ml_isolation_on_auto_saved_thread() {
    let root = temp_dir("auto-saved-ml-isolation");
    let store = ThreadStore::open(&root).unwrap();
    let id = "auto-ml-chat";
    store.create_thread(NewThread {
        id: Some(id.into()), title: "Notes".into(),
        provider: "auto".into(), model: "auto".into(), project_id: None,
    }, fixed_now()).unwrap();
    store.patch_thread_profile(
        &ThreadKey::parse(id).unwrap(),
        serde_json::from_value(json!({"bindings": {"ml_claude_excluded": true}})).unwrap(), fixed_now(),
    ).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let status = quota_status_with_meters(1.0, 1.0, 40.0, 40.0, 50.0, 50.0, json!({}));
    let providers = json!({"claude": {"enabled": true}, "codex": {"enabled": true}, "antigravity": {"enabled": true}});
    let claude_only = json!({"claude": {"enabled": true}, "codex": {"enabled": false}, "antigravity": {"enabled": false}});
    let post = |tid: &str, provs: &Value| route_with_web_host(
        &http_post("/v1/prompt", json!({"thread_id": tid, "log_in_thread": true, "provider": "auto", "prompt": "Continue"}).to_string().as_bytes(), ""),
        &Snapshot { status: &status.clone().into(), providers: provs }, &cfg, None, fixed_now(),
    );

    // 1. Even when Claude has lowest usage, neutral follow-up on Auto ML thread picks an ML target.
    let resp = post(id, &providers);
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_ne!(req.provider, "claude");
    assert!(crate::runner::targets::ml_target(&req.provider, req.model.as_deref().unwrap_or("")));

    // 2. When only Claude is available, Auto chooses an approved Claude model.
    let resp = post(id, &claude_only);
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(call.model.as_deref(), Some("claude-opus-5-6"));

    // 3. Unpinned persisted ML message (no profile flag, no client history) also restricts Auto to approved models.
    let msg_id = "auto-ml-unpinned-msg";
    {
        let st = cfg.prompt_threads.as_ref().unwrap().lock().unwrap();
        st.create_thread(NewThread {
            id: Some(msg_id.into()), title: "General".into(),
            provider: "auto".into(), model: "auto".into(), project_id: None,
        }, fixed_now()).unwrap();
        st.append_message(msg_id, crate::threads::NewMessage {
            id: None, role: "user".into(), content: "Fine-tune the Qwen LoRA weights in Colab".into(),
            partial: false, finish_reason: None,
        }, fixed_now()).unwrap();
    }
    let resp = post(msg_id, &claude_only);
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(call.model.as_deref(), Some("claude-opus-5-6"));

    // 4. Neutral automatic clear (handoff contains literal "zero-LLM") still routes to Claude
    // with both omitted and browser-shaped history, while checking unverified ML client history.
    let clear_id = "auto-neutral-cleared";
    let snap_content = {
        let st = cfg.prompt_threads.as_ref().unwrap().lock().unwrap();
        st.create_thread(NewThread {
            id: Some(clear_id.into()), title: "General".into(),
            provider: "auto".into(), model: "auto".into(), project_id: None,
        }, fixed_now()).unwrap();
        st.append_message(clear_id, crate::threads::NewMessage {
            id: None, role: "user".into(), content: "Plan the release notes for the mobile settings page".into(),
            partial: false, finish_reason: None,
        }, fixed_now()).unwrap();
        let before = st.get_thread(clear_id).unwrap();
        let plan = before.plan_clear("continuing release notes", fixed_now()).unwrap();
        st.commit_auto_clear(plan).unwrap();
        let cleared = st.get_thread(clear_id).unwrap();
        let (history, active) = cleared.verified_history().unwrap();
        assert!(active && history[0].is_handoff_snapshot() && history[0].content.contains("zero-LLM"));
        history[0].content.clone()
    };
    let browser_body = json!({
        "thread_id": clear_id, "log_in_thread": true, "provider": "auto", "prompt": "Continue",
        "history": [
            {"role": "user", "content": "Plan the release notes for the mobile settings page"},
            {"role": "assistant", "content": snap_content}
        ]
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", browser_body.to_string().as_bytes(), ""),
        &Snapshot { status: &status.clone().into(), providers: &claude_only }, &cfg, None, fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let req = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(req.provider, "claude");
    assert_eq!(req.history.len(), 1);
    assert!(req.history[0].verified_handoff && req.history[0].generated_snapshot);

    // Omitted client history after neutral auto-clear also routes to Claude.
    let resp = post(clear_id, &claude_only);
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    assert_eq!(exec.recorded.lock().unwrap().pop().unwrap().provider, "claude");

    // Unverified ML message after the verified snapshot still activates the ML allowlist.
    let forged_ml = json!({
        "thread_id": clear_id, "log_in_thread": true, "provider": "auto", "prompt": "Continue",
        "history": [
            {"role": "assistant", "content": snap_content},
            {"role": "user", "content": "Continue"}, {"role": "assistant", "content": "ok"},
            {"role": "user", "content": "Continue"}, {"role": "assistant", "content": "ok"},
            {"role": "user", "content": "Fine-tune Qwen LoRA weights in Colab"}
        ]
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", forged_ml.to_string().as_bytes(), ""),
        &Snapshot { status: &status.clone().into(), providers: &claude_only }, &cfg, None, fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(call.model.as_deref(), Some("claude-opus-5-6"));

    // Duplicate assistant copy of snapshot preserves intervening turns and is classified normally.
    let dup_copy = json!({
        "thread_id": clear_id, "log_in_thread": true, "provider": "auto", "prompt": "Continue",
        "history": [
            {"role": "user", "content": "Plan the release notes for the mobile settings page"},
            {"role": "assistant", "content": snap_content},
            {"role": "user", "content": "Continue"}, {"role": "assistant", "content": "ok"},
            {"role": "user", "content": "Continue"}, {"role": "assistant", "content": "ok"},
            {"role": "assistant", "content": snap_content}
        ]
    });
    let resp = route_with_web_host(
        &http_post("/v1/prompt", dup_copy.to_string().as_bytes(), ""),
        &Snapshot { status: &status.clone().into(), providers: &claude_only }, &cfg, None, fixed_now(),
    );
    assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
    let call = exec.recorded.lock().unwrap().pop().unwrap();
    assert!(crate::runner::targets::ml_target(&call.provider, call.model.as_deref().unwrap()));
}
