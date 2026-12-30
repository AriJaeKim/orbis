#[test]
fn schedule_delegate_and_console_provider_only_use_the_live_catalog() {
    let (dir, svc, stub) = session_harness();
    let svc = Arc::new(svc);
    stub.set_behavior(crate::runner::StubBehavior::CompleteImmediately { summary: "done".into() });
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap()
        .with_live_services(delegate_guards::healthy())
        .with_auto_policy(AutoPolicyStore::new(&dir));
    let exec = Arc::new(RouteReply);
    let dispatcher = schedule_fixture(exec.clone()).with_cloud_fallback_snapshot(Arc::new(|| {
        let (status, _) = delegate_snapshot()?;
        Some((status, json!({"codex":{"models":["next-standard"]}})))
    }));
    server.attach_schedule_routes(
        &dispatcher.routes, svc.clone(), Some(WebHostConfig::default().with_prompt_executor(exec)),
    );
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
    let service = access.service().unwrap();
    for mode in ["delegate", "console"] {
        let mut input: Value = serde_json::from_slice(&hourly_schedule(mode)).unwrap();
        input["execution_mode"] = json!(mode);
        input["use_schedule_provider"] = json!(mode == "console");
        input["provider"] = json!("codex");
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        service.request_run(id, 1).unwrap();
        assert_eq!(service.drain_pending(1).succeeded, 1, "{mode}: {:?}", service.store().get(id).unwrap().unwrap().last_outcome);
        if mode == "delegate" {
            assert_eq!(stub.recorded_runs().last().unwrap().model, "next-standard");
        } else {
            let thread = svc.get_thread(&crate::threads::scheduled_work_thread_id(id)).unwrap();
            assert_eq!(thread.messages[1].content, "codex/next-standard");
        }
    }
}

#[test]
fn console_cli_exit_survives_schedule_store_reload_without_raw_output() {
    struct Failed;
    impl PromptExecutor for Failed {
        fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            Err(crate::web_host_routes::cli_exit_failure(
                "codex",
                Some(13),
                b"Access denied: Bearer SENTINEL secret=private",
                b"echoed prompt",
            ))
        }
    }
    let (dir, svc, _) = session_harness();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_prompt_executor(Arc::new(Failed));
    let dispatcher = schedule_fixture(Arc::new(Failed));
    server.attach_schedule_routes(&dispatcher.routes, Arc::new(svc), None);
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
    let row = create_schedule(&access, &hourly_schedule("cli exit"));
    let id = row["id"].as_str().unwrap();
    let service = access.service().unwrap();
    let now = at(NOW).timestamp_millis();
    service.request_run(id, now).unwrap();
    assert_eq!(service.drain_pending(now).failed, 1);
    let stored = crate::schedules::ScheduleStore::open(dir.join("schedules.json")).unwrap();
    let record = stored.get(id).unwrap().unwrap();
    let summary = record.run_history[0].summary.as_deref().unwrap();
    assert_eq!(Some(summary), record.last_outcome.as_deref());
    assert!(
        summary.contains("HTTP 502: prompt_backend_error"),
        "{summary}"
    );
    let fields: Value = serde_json::from_str(summary.split_once("cli_failed ").unwrap().1).unwrap();
    assert_eq!(
        fields,
        json!({"provider":"codex","exit_code":13,"failure_category":"permission_denied","diagnostic":"access denied"})
    );
}

#[test]
fn schedule_auto_unhealthy_inherited_provider_skips_loopback_on_first_attempt() {
    #[derive(Default)]
    struct CloudOnly(Mutex<Vec<String>>);
    impl PromptExecutor for CloudOnly {
        fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.0.lock().unwrap().push(req.provider.clone());
            Reply("done".into()).execute(req)
        }
        fn supports_local_auto_fallback(&self) -> bool { true }
    }
    let (dir, svc, _) = session_harness();
    svc.create_thread(crate::threads::NewThread {
        id: Some("offline".into()), title: "offline".into(), provider: "claude".into(),
        model: "claude-sonnet-5-5".into(), project_id: None,
    }, at(NOW)).unwrap();
    let exec = Arc::new(CloudOnly::default());
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap().with_prompt_executor(exec.clone());
    let dispatcher = schedule_fixture(exec.clone()).with_cloud_fallback_snapshot(Arc::new(|| {
        let (status, mut providers) = delegate_snapshot()?;
        providers["claude"] = json!({"authenticated":false});
        providers["antigravity"] = json!({"installed":false});
        Some((status, providers))
    }));
    server.attach_schedule_routes(&dispatcher.routes, Arc::new(svc), None);
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
    let service = access.service().unwrap();
    let mut input: Value = serde_json::from_slice(&hourly_schedule("status")).unwrap();
    input["target_thread_id"] = json!("offline");
    input["provider"] = json!("auto");
    let row = create_schedule(&access, input.to_string().as_bytes());
    service.request_run(row["id"].as_str().unwrap(), 1).unwrap();
    assert_eq!(service.drain_pending(1).succeeded, 1);
    assert_eq!(*exec.0.lock().unwrap(), ["codex"]);
}

#[test]
fn schedule_auto_delegate_only_reselects_after_a_safe_failure() {
    for compute in [Value::Null, json!({"phase":"triage"})] {
        for (summary, retry) in [
            ("cli_not_found".to_owned(), true),
            (crate::web_host_routes::cli_exit_failure("gemini", Some(41), b"", b"").to_string(), true),
            ("cli_spawn_failed".to_owned(), true),
            ("quota_exhausted".to_owned(), true),
            ("cli_wait_failed".to_owned(), false),
            ("exited with code 1".to_owned(), false),
        ] {
            let (dir, svc, stub) = session_harness();
            stub.set_behavior(crate::runner::StubBehavior::FailImmediately { summary });
            let server = LoopbackServer::bind(0, Some(bearer())).unwrap()
                .with_live_services(delegate_guards::healthy())
                .with_auto_policy(AutoPolicyStore::new(&dir));
            let dispatcher = schedule_fixture(Arc::new(Reply("unused".into())))
                .with_cloud_fallback_snapshot(Arc::new(|| {
                    let (status, mut providers) = delegate_snapshot()?;
                    providers["claude"] = json!({"authenticated":false});
                    Some((status, providers))
                }));
            server.attach_schedule_routes(&dispatcher.routes, Arc::new(svc), None);
            let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
            let service = access.service().unwrap();
            let mut input: Value = serde_json::from_slice(&hourly_schedule("retry")).unwrap();
            input["execution_mode"] = json!("delegate");
            input["provider"] = json!("auto");
            input["compute"] = compute.clone();
            let row = create_schedule(&access, input.to_string().as_bytes());
            let id = row["id"].as_str().unwrap();
            service.request_run(id, 1).unwrap();
            assert_eq!(service.drain_pending(1).failed, 1);
            let runs = stub.recorded_runs();
            assert!(!runs.is_empty());
            assert_eq!(runs.len(), if retry { 2 } else { 1 }, "{compute} {:?}",
                service.store().get(id).unwrap().unwrap().last_outcome);
            assert!(runs.iter().all(|run| run.provider.as_str() != "claude"));
            for (i, run) in runs.iter().enumerate() {
                assert!(runs[..i].iter().all(|r| r.provider != run.provider));
            }
        }
    }
}

#[test]
fn schedule_auto_recovers_gemini_auth_in_one_console_turn_but_never_switches_a_pin() {
    #[derive(Default)]
    struct AuthFail(Mutex<Vec<String>>);
    impl PromptExecutor for AuthFail {
        fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.0.lock().unwrap().push(req.provider.clone());
            if req.provider == "codex" {
                return Reply("recovered".into()).execute(req);
            }
            Err(crate::web_host_routes::cli_exit_failure(
                "gemini", Some(41), b"token=SENTINEL", b"quota exceeded",
            ))
        }
        fn supports_local_auto_fallback(&self) -> bool { true }
    }
    let (dir, svc, _) = session_harness();
    let svc = Arc::new(svc);
    svc.create_thread(crate::threads::NewThread {
        id: Some("auth".into()), title: "auth".into(), provider: "agy".into(),
        model: "gemini-4-neon".into(), project_id: None,
    }, at(NOW)).unwrap();
    let exec = Arc::new(AuthFail::default());
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap()
        .with_prompt_executor(exec.clone());
    let dispatcher = schedule_fixture(exec.clone()).with_cloud_fallback_snapshot(Arc::new(|| {
        let (status, mut providers) = delegate_snapshot()?;
        providers["claude"] = json!({"authenticated":false});
        Some((status, providers))
    }));
    server.attach_schedule_routes(&dispatcher.routes, svc.clone(), None);
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
    let service = access.service().unwrap();
    let mut input: Value = serde_json::from_slice(&hourly_schedule("polymath")).unwrap();
    input["target_thread_id"] = json!("auth");
    input["provider"] = json!("auto");
    let row = create_schedule(&access, input.to_string().as_bytes());
    let id = row["id"].as_str().unwrap();
    let now = at(NOW).timestamp_millis();
    let run = || {
        let reply = send_schedules(&access, &json_request("POST", &schedule_run(id), &schedule_auth(), b"{}"));
        assert_eq!(reply.status, 202);
        let queued = body(&reply);
        assert_eq!(queued["run_status"], "queued");
        assert!(queued["occurrence_id"].is_string());
        let detail = body(&send_schedules(&access, &get(&schedule_item(id), &schedule_auth())));
        assert_eq!(detail["schedule"]["last_run_status"], "queued");
        service.drain_pending(now)
    };
    assert_eq!(run().succeeded, 1);
    assert_eq!(*exec.0.lock().unwrap(), ["agy", "codex"]);
    assert_eq!(svc.get_thread("auth").unwrap().messages.len(), 2);
    assert_eq!(patch(&access, id, json!({"provider":"gemini","use_schedule_provider":true})).status, 200);
    assert_eq!(run().failed, 1);
    let detail = body(&send_schedules(&access, &get(&schedule_item(id), &schedule_auth())));
    assert_eq!(detail["schedule"]["last_run_status"], "failed");
    let reason = detail["schedule"]["last_outcome"].as_str().unwrap();
    assert!(reason.contains("auth_error") && reason.contains("Sign in again"), "{reason}");
    assert!(!reason.contains("SENTINEL"));
    assert_eq!(*exec.0.lock().unwrap(), ["agy", "codex", "gemini"]);
    let update = json!({
        "provider":"auto", "use_schedule_provider":false, "compute":{"phase":"triage"}
    });
    assert_eq!(patch(&access, id, update).status, 200);
    exec.0.lock().unwrap().clear();
    assert_eq!(run().succeeded, 1);
    let calls = exec.0.lock().unwrap();
    assert_eq!(calls.last().unwrap(), "codex");
    assert!(calls.iter().all(|p| !matches!(p.as_str(), "auto" | "claude" | "bonsai")));
}

#[test]
fn prompt_provider_selection_console_preserves_low_suffix_through_cli_arguments() {
    use crate::dispatch_eval::{ProviderKind, effort_matrix::with_low_only_offer};
    use crate::web_host_routes::{build_agy_command_args_for_mode, tests::StubPromptExecutor};

    let (dir, svc, _) = session_harness();
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    let exec = Arc::new(StubPromptExecutor::new("done"));
    let dispatcher = schedule_fixture(exec.clone());
    let web = WebHostConfig::default().with_prompt_executor(exec.clone());
    server.attach_schedule_routes(&dispatcher.routes, Arc::new(svc), Some(web));
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
    let service = access.service().unwrap();
    let mut input: Value = serde_json::from_slice(&hourly_schedule("notes")).unwrap();
    input["execution_mode"] = json!("console");
    input["use_schedule_provider"] = json!(true);
    input["provider"] = json!("antigravity");
    input["model"] = json!("gemini-4-neon-low");
    let row = create_schedule(&access, input.to_string().as_bytes());
    let id = row["id"].as_str().unwrap();
    with_low_only_offer(ProviderKind::Antigravity, "gemini-4-neon", || {
        service.request_run(id, 1).unwrap();
        assert_eq!(service.drain_pending(1).succeeded, 1, "{:?}", service.store().get(id).unwrap());
    });
    let calls = exec.recorded.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let (args, model) = build_agy_command_args_for_mode(
        &calls[0], std::time::Duration::from_secs(60), false,
    ).unwrap();
    assert_eq!(model, "gemini-4-neon");
    assert!(args.windows(2).any(|pair| pair == ["--effort", "low"]), "{args:?}");
}
