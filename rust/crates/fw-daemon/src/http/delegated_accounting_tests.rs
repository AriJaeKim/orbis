use super::*;

#[test]
fn delegated_turn_is_not_accounted_and_keeps_the_thread_baseline() {
    let project = RecordedProject::new("auto", "auto");
    // Auto turns with protected or compacted history are not tracked.
    let policy = crate::context_policy::ContextPolicy {
        auto_compact_enabled: false,
        auto_clear_enabled: false,
        auto_restore_enabled: false,
        ..Default::default()
    };
    project.svc.set_context_policy(policy).unwrap();
    // ML isolation is a separate gate that can refuse a turn after a worker ran.
    let patch = json!({"safety_guardrails":{"claude_ml_context_isolation":false}});
    let patch = serde_json::from_value(patch).unwrap();
    project.toggles.apply_patch(&patch, at(NOW).timestamp_millis()).unwrap();
    let plain = "plain-project";
    let thread = crate::threads::NewThread {
        id: Some(plain.into()),
        title: "Plain project".into(),
        provider: "auto".into(),
        model: "auto".into(),
        project_id: Some("demo".into()),
    };
    project.svc.create_thread_with_initial_message(thread, Some(EARLIER), at(NOW)).unwrap();
    let mut web = WebHostConfig::new()
        .with_prompt_threads(project.svc.thread_store())
        .with_prompt_executor(Arc::new(StubPromptExecutor::new("inline")));
    web.task_routing_toggles = Some(project.toggles.clone());
    let send = |delegate_mode: &str, id: &str| {
        let input = json!({
            "thread_id":plain,"record_in_thread":true,"provider":"auto",
            "delegate_mode":delegate_mode,"prompt":FOLLOW_UP,"prompt_id":id
        });
        // The stub reports no events, and accounting needs an open trace.
        web.prompt_trace_store.push_event(
            id, crate::web_host_routes::PromptTraceEvent::new("status", "Run", "", "running", 0),
        );
        let response = route_full(
            &post(
                "/v1/prompt",
                &auth(&format!("Bearer {TOKEN}")),
                input.to_string().as_bytes(),
            ),
            &Snapshot {
                status: &dispatch_status(20., 40., 10.).into(),
                providers: &json!({}),
            },
            RouteServices {
                sessions: Some(&project.svc),
                web_host: Some(&web),
                toggles: Some(&project.toggles),
                auto_policy: Some(&project.policy),
                live_services: Some(&delegate_guards::healthy()),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        );
        assert_eq!(response.status, 200, "{id}: {}", body(&response));
        serde_json::to_value(web.prompt_trace_store.snapshot(id, None).accounting).unwrap()
    };
    let first = send("off", "inline-1");
    assert_eq!(first["cache_divergence"]["divergence_reason"], "no_baseline", "{first}");
    let total = first["cache_divergence"]["total_pieces"].as_u64().unwrap();
    assert!(project.runner.recorded_runs().is_empty());

    let delegated = send("smart", "delegated");
    let runs = project.runner.recorded_runs();
    assert_eq!(runs.len(), 1, "{delegated}");
    let run = &runs[0];
    project.runner.finish_success(&run.run_id, "done").unwrap();
    assert!(delegated.get("cache_divergence").is_none(), "{delegated}");
    assert!(delegated.get("usage_anchor").is_none(), "{delegated}");

    // Still compared with the first turn, not the longer delegated one.
    let next = send("off", "inline-2");
    assert_eq!(next["cache_divergence"]["divergence_reason"], "prefix_preserved", "{next}");
    assert_eq!(next["cache_divergence"]["preserved_prefix_pieces"], total, "{next}");
}
