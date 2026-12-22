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
        status: &status,
        providers: &providers,
    };
    let send = |body: Value| {
        let req = http_post("/v1/prompt", &serde_json::to_vec(&body).unwrap(), "");
        route_with_web_host(&req, &snap, &cfg, None, fixed_now())
    };

    // With isolation enabled (default), Auto, saved-route, and project-assigned Claude reject ML prompts.
    assert_eq!(
        send(json!({"provider": "auto", "prompt": "Review Qwen embeddings"})).status,
        503
    );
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
        status: &status,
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
