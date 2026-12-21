use super::*;
use crate::threads::{NewMessage, NewThread};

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
                    status,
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
        status: &status,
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
                status: &status,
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

#[test]
fn stale_browser_history_is_rebuilt_from_verified_clear_without_pending_prompt() {
    let root = temp_dir("saved-stale-clear");
    let store = ThreadStore::open(&root).unwrap();
    let id = "cleared";
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Chat".into(),
                project_id: None,
                provider: "codex".into(),
                model: "gpt-6.3-astra".into(),
            },
            fixed_now(),
        )
        .unwrap();
    let append = |role: &str, content: &str| {
        store
            .append_message(
                id,
                NewMessage {
                    id: None,
                    role: role.into(),
                    content: content.into(),
                    partial: false,
                    finish_reason: None,
                },
                fixed_now(),
            )
            .unwrap();
    };
    append("user", "Original notes");
    let plan = store
        .get_thread(id)
        .unwrap()
        .plan_clear("Keep the summary", fixed_now())
        .unwrap();
    store.commit_auto_clear(plan).unwrap();
    append("user", "New question");
    append("assistant", "Verified answer");
    append("user", "Continue");
    let snapshot = store.get_thread(id).unwrap().verified_history().unwrap().0[0]
        .content
        .clone();
    let exec = Arc::new(StubPromptExecutor::new("ok"));
    let cfg = WebHostConfig::new()
        .with_prompt_threads(Arc::new(Mutex::new(store)))
        .with_prompt_executor(exec.clone());
    let (status, providers) = cloud_snapshot_for_test()().unwrap();
    let body = json!({"thread_id":id, "provider":"auto", "log_in_thread":true, "prompt":"Continue",
        "history":[{"role":"user","content":"stale pre-clear text"},
            {"role":"assistant","content":snapshot}, {"role":"user","content":"New question"},
            {"role":"assistant","content":"Stale unredacted answer"}]});
    let response = route_with_web_host(
        &http_post("/v1/prompt", body.to_string().as_bytes(), ""),
        &Snapshot {
            status: &status,
            providers: &providers,
        },
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(response.status, 200, "{}", parse_json_body(&response));
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let history = &calls[0].history;
    assert_eq!(
        history
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        [snapshot.as_str(), "New question", "Verified answer"]
    );
    assert!(history[0].verified_handoff && history[0].generated_snapshot);
}
