#[test]
fn worker_plan_matches_complexity_and_filters_held_or_author_fallbacks() {
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let preview = |status: &Value, input: Value| {
        let r = send_dispatch(
            status,
            &json!({}),
            &post("/v1/dispatch/evaluate", &hdr, input.to_string().as_bytes()),
        );
        assert_eq!(r.status, 200, "{}", body(&r));
        body(&r)
    };
    let mut status = dispatch_status(70.0, 40.0, 10.0);
    for (task, model, effort) in [
        (
            json!({"task_kind":"mechanical","risk_level":"low"}),
            "gemini-4-hydrogen",
            "low",
        ),
        (
            json!({"task_kind":"implementation","risk_level":"medium"}),
            "gemini-4-neon",
            "medium",
        ),
        (
            json!({"task_kind":"review","risk_level":"medium"}),
            "gemini-4-neon",
            "medium",
        ),
        (
            json!({"task_kind":"implementation","risk_level":"medium","scope_size":"large"}),
            "gemini-4-neon",
            "high",
        ),
        (
            json!({"task_kind":"fix","risk_level":"high"}),
            "gemini-4-neon",
            "high",
        ),
    ] {
        let plan = preview(&status, task);
        assert_eq!(plan["action"], "delegate", "{plan}");
        assert_eq!(plan["model_family"], "gemini");
        assert_eq!(plan["model_id"], model);
        assert_eq!(plan["effort"], effort);
        assert_eq!(plan["fallback"], plan["eligible_fallbacks"][0]);
        assert_eq!(plan["eligible_fallbacks"][1]["provider"], "claude");
        assert_eq!(plan["reason_codes"][0], plan["reason"]);
        assert!(plan["policy_revision"].is_number());
    }
    status["provider_pacing_modes"] = json!({"gemini":"hold"});
    for (kind, risk, model, effort) in [
        ("mechanical", "low", "gpt-6-luna", "low"),
        ("fix", "medium", "gpt-6.1-terra", "medium"),
        ("implementation", "medium", "gpt-6.2-sol", "medium"),
        ("implementation", "high", "gpt-6.3-astra", "high"),
    ] {
        let plan = preview(&status, json!({"task_kind":kind,"risk_level":risk}));
        assert_eq!(plan["model_family"], "openai", "{plan}");
        assert_eq!(plan["model_id"], model);
        assert_eq!(plan["effort"], effort);
        assert_eq!(plan["eligible_fallbacks"].as_array().unwrap().len(), 1);
        assert_eq!(plan["eligible_fallbacks"][0]["provider"], "claude");
    }
    let blind = preview(
        &status,
        json!({"task_kind":"blind_review","risk_level":"medium","author":"codex"}),
    );
    assert_eq!(blind["model_family"], "anthropic");
    assert_eq!(blind["worker_role"], "reviewer");
    assert_eq!(blind["eligible_fallbacks"], json!([]));
    let missing = preview(
        &status,
        json!({"task_kind":"blind_review","risk_level":"low"}),
    );
    assert_eq!(missing["action"], "hold");
    let sensitive = preview(
        &status,
        json!({"task_kind":"fix","risk_level":"low","touched_paths":["src/AUTH.rs"]}),
    );
    assert_eq!(sensitive["action"], "approval_required", "{sensitive}");
    assert_eq!(sensitive["allowed"], false);
    assert_eq!(sensitive["model_id"], "gpt-6.3-astra");
    assert_eq!(sensitive["isolation"], "worktree");
    assert_eq!(sensitive["review_panel"], json!(["anthropic"]));
    let text = json!({"task_kind":"mechanical","risk_level":"low","text_only":true});
    status["meters"]["qwen4"] = json!({"online":true,"as_of":NOW});
    status["host_memory"] = json!({"used_percent":50.0});
    assert_eq!(preview(&status, text.clone())["model_family"], "openai");
    status["meters"]["qwen4"]["stale"] = json!(true);
    assert_eq!(preview(&status, text)["model_family"], "openai");
}

#[test]
fn preview_and_auto_delegate_use_the_same_path_and_author_constraints() {
    let (root, svc, stub) = session_harness();
    let store = AutoPolicyStore::new(&root);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let parent = br#"{"id":"parent","title":"Review","provider":"codex","model":"gpt-6.2-sol"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &hdr, parent)).status,
        201
    );
    let request = |path: &str, input: &Value| {
        route_full(
            &post(path, &hdr, input.to_string().as_bytes()),
            &Snapshot {
                status: &dispatch_status(70.0, 40.0, 10.0),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&svc),
                auto_policy: Some(&store),
                live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let mut task = json!({"task_kind":"blind_review", "risk_level":"medium",
        "author_provider":"gemini","prompt":"Review the change","touched_paths":["src/reader.rs"]});
    let preview = body(&request("/v1/dispatch/evaluate", &task));
    assert_eq!(preview["model_id"], "gpt-6.2-sol");
    let delegate = |task: &Value| {
        let mut input = task.clone();
        input["parent_thread_id"] = json!("parent");
        input["provider"] = json!("auto");
        input["id"] = if task["touched_paths"][0] == "src/auth.rs" {
            json!("blocked")
        } else {
            json!("child")
        };
        request("/v1/delegates", &input)
    };
    let response = delegate(&task);
    assert_eq!(response.status, 201, "{}", body(&response));
    assert_eq!(body(&response)["delegate"]["model"], preview["model_id"]);
    assert!(body(&response)["command_plan"].get("stdin_prompt").is_none());
    assert!(!body(&response).to_string().contains("src/reader.rs"));
    let runs = stub.recorded_runs();
    assert!(
        runs[0]
            .plan
            .stdin_prompt
            .as_ref()
            .unwrap()
            .contains("src/reader.rs")
    );
    stub.finish_success("child", "ok").unwrap();
    task["touched_paths"] = json!(["src/auth.rs"]);
    assert_eq!(
        code(&delegate(&task)),
        "auto_delegate_requires_confirmation"
    );
    assert_eq!(stub.recorded_runs().len(), 1);
    let policy = crate::auto_policy::AutoPolicy {
        auto_delegate_mode: crate::auto_policy::AutoDelegateMode::Off,
        updated_at_ms: at(NOW).timestamp_millis(),
        ..Default::default()
    };
    std::fs::write(store.policy_path(), serde_json::to_vec(&policy).unwrap()).unwrap();
    task["touched_paths"] = json!([]);
    let inline = body(&request("/v1/dispatch/evaluate", &task));
    assert_eq!(inline["action"], "inline");
    assert_eq!(inline["allowed"], false);
    assert_eq!(inline["policy_revision"], policy.updated_at_ms);
}
