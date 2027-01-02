use super::*;
use crate::threads::NewThread;

/// Sends one prompt per case and checks the effort that reached the provider.
#[test]
fn prompt_effort_prefers_request_then_thread_then_triage_then_model_default() {
    let root = temp_dir("thread-effort-precedence");
    let store = ThreadStore::open(&root).unwrap();
    let triage = "link-investigation-triage";
    for (id, provider, model) in [
        (triage, "agy", "gemini-helium"),
        ("astra", "codex", "gpt-6.3-astra"),
        ("sonnet", "claude", "claude-sonnet-5-5"),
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
    let store = Arc::new(Mutex::new(store));
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let snap = Snapshot { status: &status.into(), providers: &providers };

    let cases = [
        // (thread, provider, model, saved, requested, expected)
        (triage, "agy", "gemini-helium", Some("high"), Some("medium"), Some("medium")),
        (triage, "agy", "gemini-helium", Some("high"), None, Some("high")),
        (triage, "agy", "gemini-helium", None, None, Some("low")),
        // Helium has no such level, so the next default applies.
        (triage, "agy", "gemini-helium", Some("ultra"), None, Some("low")),
        ("astra", "codex", "gpt-6.3-astra", Some("ultra"), None, Some("ultra")),
        ("astra", "codex", "gpt-6.3-astra", Some("ultra"), Some("low"), Some("low")),
        ("astra", "codex", "gpt-6.3-astra", None, None, None),
        // Each thread keeps its own level, and an unsupported one never fails the prompt.
        ("sonnet", "claude", "claude-sonnet-5-5", Some("high"), None, Some("high")),
        ("sonnet", "claude", "claude-sonnet-5-5", Some("persistent"), None, None),
    ];
    for (id, provider, model, saved, requested, expected) in cases {
        store
            .lock()
            .unwrap()
            .patch_thread(id, serde_json::from_value(json!({"effort": saved})).unwrap())
            .unwrap();
        let mut body = json!({
            "thread_id": id, "log_in_thread": true, "provider": provider,
            "model": model, "prompt": "Summarize links"
        });
        if let Some(effort) = requested {
            body["effort"] = json!(effort);
        }
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        let case = format!("{id} saved {saved:?} requested {requested:?}");
        assert_eq!(resp.status, 200, "{case}: {}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.effort.as_deref(), expected, "{case}");
    }

    // With the picker on Auto, the thread's saved model and saved level both apply.
    store
        .lock()
        .unwrap()
        .patch_thread(triage, serde_json::from_value(json!({"effort": "xhigh"})).unwrap())
        .unwrap();
    let body = json!({
        "thread_id": triage, "log_in_thread": true, "provider": "auto", "effort": "auto",
        "prompt": "Summarize links"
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
    assert_eq!(req.model.as_deref(), Some("gemini-helium"));
    assert_eq!(req.effort.as_deref(), Some("xhigh"));
}

#[test]
fn thread_effort_support_follows_each_models_own_levels() {
    use super::prompt_provider_selection::supported_thread_effort;
    for (level, model, kept) in [
        ("high", Some("gemini-4-carbon"), true),
        ("low", Some("google/gemini-4-carbon-xhigh"), true),
        ("xhigh", Some("gemini-4-carbon"), false),
        ("max", Some("gemini-4-carbon"), false),
        ("xhigh", Some("gemini-4-neon"), true),
        ("max", Some("gemini-helium"), false),
        ("ultra", Some("gpt-6.3-astra"), true),
        ("persistent", Some("gpt-6.3-astra"), true),
        ("ultrathink", Some("claude-sonnet-5-5"), true),
        ("ultrathink", Some("gpt-6.3-astra"), false),
        ("ultra", None, false),
        ("high", None, true),
    ] {
        let expected = kept.then(|| level.to_owned());
        assert_eq!(supported_thread_effort(Some(level), model, "auto", &Value::Null), expected, "{level} on {model:?}");
    }
    assert_eq!(supported_thread_effort(None, Some("gpt-6.3-astra"), "codex", &Value::Null), None);
    let providers = json!({"antigravity": {"models": [
        "gemini-helium", {"id":"google/gemini-helium","supported_effort_levels":["low"]}
    ]}});
    let allowed = |id| supported_thread_effort(Some("high"), Some(id), "agy", &providers);
    assert_eq!(allowed("gemini-helium:high").as_deref(), Some("high"));
    assert_eq!(allowed("google/gemini-helium"), None);
}

/// A task rule moves the prompt to another model, so the level is checked against that model.
#[test]
fn a_task_route_uses_the_thread_level_its_model_supports() {
    let root = temp_dir("thread-effort-task-route");
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("chat".into()),
                title: "Chat".into(),
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
                project_id: None,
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
            &crate::toggles::TogglePatch { auto_routing_rules: Some(rules), ..Default::default() },
            fixed_now().timestamp_millis(),
        )
        .unwrap();
    let store = Arc::new(Mutex::new(store));
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(store.clone())
        .with_prompt_executor(exec.clone());
    cfg.task_routing_toggles = Some(toggles);
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    for (saved, requested, expected) in [
        (Some("ultrathink"), None, "ultrathink"),
        (Some("ultra"), None, "low"),
        (Some("high"), None, "high"),
        (Some("high"), Some("medium"), "medium"),
        (None, None, "low"),
    ] {
        store
            .lock()
            .unwrap()
            .patch_thread("chat", serde_json::from_value(json!({"effort": saved})).unwrap())
            .unwrap();
        let body = json!({"thread_id":"chat", "provider":"auto", "log_in_thread":true,
            "effort":requested, "prompt":"Adjust the palette"});
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &Snapshot { status: &status.clone().into(), providers: &providers },
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(req.effort.as_deref(), Some(expected), "saved {saved:?} requested {requested:?}");
    }
}

/// Projects, feeds and schedules pick their own route, so a thread's old level must not leak in.
#[test]
fn a_route_the_thread_does_not_own_ignores_its_saved_effort() {
    let root = temp_dir("thread-effort-unowned-route");
    let store = ThreadStore::open(&root).unwrap();
    let feed = store.ensure_project_thread("demo", None).unwrap().id;
    for id in ["target-lead", "orch-lead", "chat"] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: "Lead".into(),
                    provider: "codex".into(),
                    model: "gpt-6.3-astra".into(),
                    project_id: None,
                },
                fixed_now(),
            )
            .unwrap();
        store
            .patch_thread(id, serde_json::from_value(json!({"effort": "max"})).unwrap())
            .unwrap();
    }
    fs::write(
        root.join("projects.json"),
        json!([
            {"id":"target", "orchestrator_thread_id":"target-lead", "providers":["codex"],
             "target":{"provider":"codex", "model":"gpt-6.3-astra"}},
            {"id":"orch", "orchestrator_thread_id":"orch-lead", "providers":["codex"],
             "orchestrator":"codex"},
            {"id":"demo", "providers":["codex"], "target":{"provider":"codex", "model":"gpt-6.3-astra"}}
        ])
        .to_string(),
    )
    .unwrap();
    // A level saved for a feed before projects controlled it.
    let prefs = root.join("sessions/threads").join(format!("{feed}.preferences"));
    fs::write(&prefs, br#"{"effort":"max","title":null,"pinned":false,"starred":false,"archived":false}"#).unwrap();
    assert_eq!(store.get_thread(&feed).unwrap().effort.as_deref(), Some("max"));

    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let feed = feed.as_str();
    for (id, record, scheduled, expected) in [
        ("target-lead", true, false, None),
        ("target-lead", false, false, None),
        ("orch-lead", true, false, None),
        ("orch-lead", false, false, None),
        (feed, true, false, None),
        (feed, false, false, None),
        ("chat", true, true, None),
        ("chat", false, true, None),
        // The same thread still uses its level for its own prompts.
        ("chat", true, false, Some("max")),
        ("chat", false, false, Some("max")),
    ] {
        cfg.scheduled_turn = scheduled;
        let mut body = json!({"thread_id": id, "provider": "auto", "prompt": "Summarize status"});
        body[if record { "record_in_thread" } else { "log_in_thread" }] = json!(true);
        if scheduled {
            body["provider"] = json!("codex");
            body["model"] = json!("gpt-6.3-astra");
        }
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &Snapshot { status: &status.clone().into(), providers: &providers },
            &cfg,
            None,
            fixed_now(),
        );
        let case = format!("{id} record {record} scheduled {scheduled}");
        assert_eq!(resp.status, 200, "{case}: {}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.provider, "codex", "{case}");
        assert_eq!(req.effort.as_deref(), expected, "{case}");
    }
}

/// A recorded scheduled turn may inherit the thread's route, but never its saved level.
#[test]
fn a_recorded_scheduled_turn_without_a_provider_ignores_the_saved_effort() {
    let root = temp_dir("thread-effort-scheduled-inherit");
    let store = ThreadStore::open(&root).unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("chat".into()),
                title: "Chat".into(),
                provider: "claude".into(),
                model: "claude-sonnet-5-5".into(),
                project_id: None,
            },
            fixed_now(),
        )
        .unwrap();
    store
        .patch_thread("chat", serde_json::from_value(json!({"effort": "high"})).unwrap())
        .unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, mut providers) = cloud_snapshot_for_test()().unwrap();
    for (scheduled, auto, healthy, provider, expected) in [
        (false, false, true, "claude", Some("high")),
        (true, false, true, "claude", None),
        (true, true, true, "claude", None),
        // The new provider uses the admitted route level, not the thread's saved high.
        (true, true, false, "codex", Some("medium")),
    ] {
        cfg.scheduled_turn = scheduled;
        cfg.schedule_auto = auto;
        providers["claude"]["enabled"] = json!(healthy);
        let body = json!({"thread_id": "chat", "record_in_thread": true, "prompt": "Summarize status"});
        let resp = route_with_web_host(
            &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
            &Snapshot { status: &status.clone().into(), providers: &providers },
            &cfg,
            None,
            fixed_now(),
        );
        let case = format!("scheduled {scheduled} auto {auto} healthy {healthy}");
        assert_eq!(resp.status, 200, "{case}: {}", parse_json_body(&resp));
        let req = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(req.provider, provider, "{case}");
        assert_eq!(req.effort.as_deref(), expected, "{case}");
    }
}

#[test]
fn prompt_provider_selection_light_menu_executes_cloud_pin_and_rejects_unsupported_effort() {
    let root = temp_dir("light-prompt-menu");
    let toggles = ToggleStore::new(&root);
    let (status, mut providers) = cloud_snapshot_for_test()().unwrap();
    providers["claude"]["models"] = json!([{"id":"claude-haiku-5-5","supported_effort_levels":["low"]}]);
    providers["qwen4"] = json!({"models":["local-only"]});
    let menu = json!(crate::auto_task_routing::model_choices(&providers));
    let light = menu["light"].as_array().unwrap();
    assert!(!light.contains(&json!("local-only")));
    assert!(light.contains(&json!("claude-haiku-5-5")));
    let mut rules = crate::auto_task_routing::default_rules();
    rules[0].model = "claude-haiku-5-5".into();
    rules[0].match_keywords.push("palette".into());
    toggles.apply_patch(&crate::toggles::TogglePatch {
        auto_routing_rules: Some(rules), ..Default::default()
    }, fixed_now().timestamp_millis()).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let mut cfg = WebHostConfig::new().with_prompt_executor(exec.clone());
    cfg.task_routing_toggles = Some(toggles);
    let post = |level| route_with_web_host(
        &http_post("/v1/prompt", json!({"provider":"auto","effort":level,"prompt":"Adjust the palette"}).to_string().as_bytes(),""),
        &Snapshot { status: &status.clone().into(), providers: &providers }, &cfg, None, fixed_now());
    let bad = post("high");
    assert_eq!(bad.status, 400, "{}", parse_json_body(&bad));
    assert_eq!(parse_json_body(&bad)["error"]["code"], "invalid_effort");
    assert!(exec.recorded.lock().unwrap().is_empty());
    let good = post("low");
    assert_eq!(good.status, 200, "{}", parse_json_body(&good));
    let request = exec.recorded.lock().unwrap().pop().unwrap();
    assert_eq!(request.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(request.effort.as_deref(), Some("low"));
}

#[test]
fn prompt_provider_selection_saved_terra_requires_its_own_discovery_and_effort() {
    use crate::dispatch_eval::{ProviderKind, TERRA_MODEL, effort_matrix};
    const SOL: &str = "gpt-6.2-sol";
    for include_terra in [false, true] {
        let root = temp_dir("saved-auto-discovery");
        let store = ThreadStore::open(&root).unwrap();
        store.create_thread(NewThread {
            id: Some("chat".into()), title: "Chat".into(), project_id: None,
            provider: "codex".into(), model: TERRA_MODEL.into(),
        }, fixed_now()).unwrap();
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let mut cfg = WebHostConfig::new()
            .with_prompt_threads(Arc::new(Mutex::new(store)))
            .with_prompt_executor(exec.clone());
        cfg.task_routing_toggles = Some(ToggleStore::new(&root));
        let (status, _) = cloud_snapshot_for_test()().unwrap();
        let providers = json!({
            "codex":{"enabled":true}, "claude":{"enabled":false}, "antigravity":{"enabled":false}
        });
        let body = json!({"thread_id":"chat", "log_in_thread":true,
            "provider":"auto", "prompt":"Implement a new menu layout"});
        let mut catalog = effort_matrix::fixture_catalog(ProviderKind::Codex).unwrap();
        catalog.models.retain(|m| m.id == SOL || (include_terra && m.id == TERRA_MODEL));
        for model in &mut catalog.models {
            if model.id == TERRA_MODEL {
                model.supported_effort_levels = vec!["low".into()];
            }
        }
        effort_matrix::with_catalog(ProviderKind::Codex, catalog, || {
            let response = route_with_web_host(
                &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
                &Snapshot { status: &status.clone().into(), providers: &providers }, &cfg, None, fixed_now(),
            );
            assert_eq!(response.status, 200, "{}", parse_json_body(&response));
        });
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let expected = if include_terra { (TERRA_MODEL, "low") } else { (SOL, "medium") };
        assert_eq!(calls[0].model.as_deref(), Some(expected.0));
        assert_eq!(calls[0].effort.as_deref(), Some(expected.1));
    }
}
