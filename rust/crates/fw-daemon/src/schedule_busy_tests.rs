    struct RouteReply;
    impl crate::web_host_routes::PromptExecutor for RouteReply {
        fn execute(
            &self,
            request: &crate::web_host_routes::ResolvedPromptRequest,
        ) -> Result<crate::web_host_routes::PromptExecutionOutput, crate::web_host_routes::PromptError> {
            Ok(crate::web_host_routes::PromptExecutionOutput {
                reply: format!("{}/{}", request.provider, request.model.as_deref().unwrap_or("default")),
                provider: request.provider.clone(),
                model: request.model.clone().unwrap_or_default(),
                latency_ms: None,
            })
        }
    }

    #[test]
    fn schedule_dispatch_legacy_codex_uses_default_model_until_explicit_opt_out() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let thread = svc.get_thread("main-console").unwrap();
        assert_ne!(thread.provider, "codex");
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(Arc::new(RouteReply));
        let dispatcher = schedule_fixture(Arc::new(RouteReply));
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("legacy")).unwrap();
        input["provider"] = json!("codex");
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        let path = dir.join(SCHEDULES_FILE_NAME);
        let mut data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let job = &mut data["items"][0];
        job["legacy_target"] = json!(true);
        job["target_thread_id"] = json!("main-console");
        job.as_object_mut().unwrap().remove("use_schedule_provider");
        std::fs::write(&path, data.to_string()).unwrap();

        service.request_run(id, 1).unwrap();
        assert_eq!(service.drain_pending(1).succeeded, 1);
        let first = svc.get_thread("main-console").unwrap();
        assert_eq!(first.messages[1].content, "codex/default");
        assert_eq!(first.provider, thread.provider);
        assert_eq!(patch(&access, id, json!({"use_schedule_provider":false})).status, 200);
        let reopened = ScheduleStore::open(&path).unwrap();
        assert!(!reopened.get(id).unwrap().unwrap().use_schedule_provider);
        service.request_run(id, 2).unwrap();
        assert_eq!(service.drain_pending(2).succeeded, 1);
        let second = svc.get_thread("main-console").unwrap();
        assert_eq!(second.messages[3].content, format!("{}/{}", thread.provider, thread.model));
    }

    #[test]
    fn scheduled_console_can_pin_a_provider_and_keep_the_same_thread() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let executor = Arc::new(RouteReply);
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(executor.clone());
        let dispatcher = schedule_fixture(executor);
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web.clone()));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("pinned")).unwrap();
        input["cadence"] = json!({"kind":"cron","expression":"17 * * * *"});
        input["use_schedule_provider"] = json!(true);
        input["provider"] = json!("codex");
        input["model"] = json!("gpt-5.4");
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        assert_eq!(patch(&access, id, json!({"provider": "auto"})).status, 400);
        let due = service.store().get(id).unwrap().unwrap().next_run_at_ms.unwrap();
        let guard = web.hold_schedule_test_prompt("main-console");
        assert_eq!(service.tick(due).deferred_busy, 1);
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
        drop(guard);
        assert_eq!(service.tick(due + 1).succeeded, 1);
        assert_eq!(service.tick(due + 2).succeeded, 0);
        let thread = svc.get_thread("main-console").unwrap();
        assert_ne!(thread.provider, "codex");
        assert_eq!(thread.messages.len(), 2);
        assert_eq!(thread.messages[1].content, "codex/gpt-5.4");
        let reopened = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let saved = reopened.get(id).unwrap().unwrap();
        assert!(saved.use_schedule_provider);
        assert_eq!(saved.run_count, 1);
    }

    #[test]
    fn schedule_busy_console_releases_claim_then_posts_once_with_private_executor() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(reply.clone());
        let dispatcher = PromptExecutorScheduleDispatcher::new(reply)
            .with_cloud_fallback_snapshot(Arc::new(|| {
                Some((json!({"provider_pacing_modes":{"codex":"hold"}}), json!({})))
            }));
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web.clone()));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("busy")).unwrap();
        input["provider"] = json!("codex");
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        let now = at(NOW).timestamp_millis();
        let queued = service.request_run(id, now).unwrap();
        let marker = dir.join("schedule-outputs").join(id).join("1.started");
        let guard = web.hold_schedule_test_prompt("main-console");
        for i in 0..3 {
            if i == 2 {
                server
                    .active_web_prompts
                    .store(MAX_CONCURRENT_WEB_PROMPTS, Ordering::Release);
            }
            let report = service.tick(now + i);
            assert_eq!((report.deferred_busy, report.failed), (1, 0), "{report:?}");
            assert!(!marker.exists());
            assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
            assert_eq!(
                service.store().get(id).unwrap().unwrap().run_history,
                queued.run_history
            );
        }
        drop(guard);
        server.active_web_prompts.store(0, Ordering::Release);
        assert_eq!(service.tick(now + 3).succeeded, 1);
        assert_eq!(service.tick(now + 4).succeeded, 0);
        assert!(marker.exists());
        let messages = svc.get_thread("main-console").unwrap().messages;
        assert_eq!(messages.len(), 2);
        assert!(
            messages[0]
                .content
                .contains(&queued.run_history[0].occurrence_id)
        );
        assert_eq!(messages[1].content, "done");
    }

    #[test]
    fn schedule_busy_console_preserves_every_accepted_run_at_capacity() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(reply.clone());
        let dispatcher = schedule_fixture(reply);
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web.clone()));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let row = create_schedule(&access, &hourly_schedule("backlog"));
        let id = row["id"].as_str().unwrap();
        let guard = web.hold_schedule_test_prompt("main-console");
        for i in 0..MAX_RUN_HISTORY {
            service.request_run(id, i as i64).unwrap();
        }
        let queued = service.store().get(id).unwrap().unwrap();
        let due = queued.next_run_at_ms.unwrap();
        assert_eq!(service.tick(due).deferred_busy, MAX_RUN_HISTORY);
        assert!(matches!(service.request_run(id, due), Err(crate::schedules::ScheduleError::Backlogged)));
        assert_eq!(service.store().get(id).unwrap().unwrap(), queued);
        drop(guard);
        assert_eq!(service.tick(due + 1).succeeded, MAX_RUN_HISTORY);
        let messages = svc.get_thread("main-console").unwrap().messages;
        assert_eq!(messages.len(), MAX_RUN_HISTORY * 2);
        for run in queued.run_history {
            assert_eq!(messages.iter().filter(|m| m.content.contains(&run.occurrence_id)).count(), 1);
        }
        assert_eq!(service.tick(due + 2).succeeded, 1);
    }

    #[test]
    fn schedule_busy_console_retry_leaves_one_dispatch_for_due_direct() {
        let (dir, svc, _) = session_harness();
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(reply.clone());
        let dispatcher = schedule_fixture(reply);
        server.attach_schedule_routes(&dispatcher.routes, Arc::new(svc), Some(web.clone()));
        let access = ScheduleAccess::open_with_limits(
            &dir,
            Box::new(dispatcher),
            crate::schedules::ScheduleResourceLimits::daemon_default(),
            Some(Arc::new(|| Some(50.0))),
        );
        let service = access.service().unwrap();
        let console = create_schedule(&access, &hourly_schedule("busy"));
        let mut input: Value = serde_json::from_slice(&hourly_schedule("direct")).unwrap();
        input["execution_mode"] = json!("direct");
        input["provider"] = json!("codex");
        input["cadence"]["interval_secs"] = json!(60);
        let direct = create_schedule(&access, input.to_string().as_bytes());
        let id = direct["id"].as_str().unwrap();
        let due = service.store().get(id).unwrap().unwrap().next_run_at_ms.unwrap();
        let _guard = web.hold_schedule_test_prompt("main-console");
        service.request_run(console["id"].as_str().unwrap(), due - 1).unwrap();
        assert_eq!(service.tick(due - 1).deferred_busy, 1);
        for now in [due, due + 60_000] {
            let report = service.tick(now);
            assert_eq!((report.deferred_busy, report.succeeded, report.deferred_cap), (1, 1, 0), "{report:?}");
        }
        assert_eq!(service.store().get(id).unwrap().unwrap().run_count, 2);
    }

    #[test]
    fn schedule_busy_console_retry_leaves_one_dispatch_for_due_catalog_loop() {
        use crate::modular_choices::{CALIBRATION_ID, LoopToggleRequest, ModularChoicesStore};
        use crate::schedules::{CONSOLE_BUSY, DueScheduleRun, ExecutionMode, ScheduleDispatcher, ScheduleResourceLimits};
        struct BusyConsole;
        impl ScheduleDispatcher for BusyConsole {
            fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
                if run.execution_mode == ExecutionMode::Console {
                    return Err(CONSOLE_BUSY.into());
                }
                assert_eq!(run.schedule_id, format!("loop:{CALIBRATION_ID}"));
                Ok("done".into())
            }
        }
        let dir = crate::storage::tests::temp_root("busy-console-catalog");
        let access = ScheduleAccess::open_with_limits(
            &dir,
            Box::new(BusyConsole),
            ScheduleResourceLimits::daemon_default(),
            Some(Arc::new(|| Some(50.0))),
        );
        let service = access.service().unwrap();
        ModularChoicesStore::new(&dir).toggle_loop(&LoopToggleRequest {
            actions_mode: None,
            id: CALIBRATION_ID.into(),
            enabled: Some(true),
            ..Default::default()
        }, 0).unwrap();
        service.tick(0);
        let due = chrono::TimeDelta::hours(4).num_milliseconds();
        let console = create_schedule(&access, &hourly_schedule("busy"));
        service.request_run(console["id"].as_str().unwrap(), due - 1).unwrap();
        assert_eq!(service.tick(due - 1).deferred_busy, 1);
        assert_eq!(service.store().count_due(due), 0);
        let report = service.tick(due);
        assert_eq!((report.deferred_busy, report.succeeded, report.deferred_cap), (1, 1, 0), "{report:?}");
        assert_eq!(service.tick(due + 1).succeeded, 0);
    }

    #[test]
    fn schedule_orchestrator_pins_and_compute_cross_console_delegate_and_direct_holds() {
        let (dir, svc, stub) = session_harness();
        let svc = Arc::new(svc);
        stub.set_behavior(crate::runner::StubBehavior::CompleteImmediately {
            summary: "done".into(),
        });
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap()
            .with_prompt_executor(reply.clone())
            .with_live_services(delegate_guards::healthy())
            .with_auto_policy(AutoPolicyStore::new(&dir));
        let dispatcher = schedule_fixture(reply).with_cloud_fallback_snapshot(Arc::new(|| {
            let (mut status, providers) = delegate_snapshot()?;
            status["provider_pacing_modes"] = json!({"codex":"hold"});
            Some((status, providers))
        }));
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), None);
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        for mode in ["console", "delegate", "direct"] {
            for provider in ["auto", "codex"] {
                // Only Console runs on the Main Console are the orchestrator.
                for name in ["ordinary", "Neon"] {
                    let allowed = mode == "console";
                    let mut input: Value = serde_json::from_slice(&hourly_schedule(name)).unwrap();
                    input["execution_mode"] = json!(mode);
                    input["provider"] = json!(provider);
                    input["compute"] = json!({"phase":"build"});
                    input["use_schedule_provider"] = json!(mode == "console" && provider == "codex");
                    let item = create_schedule(&access, input.to_string().as_bytes());
                    let id = item["id"].as_str().unwrap();
                    let messages = || svc.get_thread("main-console").unwrap().messages.len();
                    let before = messages();
                    service.request_run(id, 1).unwrap();
                    let report = service.drain_pending(1);
                    // Delegates also record completion summaries on their parent.
                    if mode == "console" {
                        const MESSAGES_PER_TURN: usize = 2;
                        assert_eq!(messages() - before, MESSAGES_PER_TURN * usize::from(allowed));
                    }
                    let outcome = service.store().get(id).unwrap().unwrap().last_outcome;
                    assert_eq!(report.succeeded, usize::from(allowed),
                        "{mode}/{provider}/{name}: {outcome:?}");
                }
            }
        }
        assert_eq!(stub.recorded_runs().len(), 0, "delegate-mode runs are workers and stay held");
    }
