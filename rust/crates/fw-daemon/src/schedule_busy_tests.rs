    #[test]
    fn schedule_console_uses_schedule_target_and_checks_its_hold() {
        struct EchoTarget;
        impl PromptExecutor for EchoTarget {
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                let model = req.model.clone().unwrap_or_default();
                Ok(PromptExecutionOutput {
                    reply: format!("{}:{model}", req.provider),
                    provider: req.provider.clone(),
                    model,
                    latency_ms: None,
                })
            }
        }
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        assert_eq!(svc.get_thread("main-console").unwrap().provider, "bonsai");
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap()
            .with_prompt_executor(Arc::new(EchoTarget));
        let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let state = held.clone();
        let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(EchoTarget))
            .with_cloud_fallback_snapshot(Arc::new(move || {
                let provider = if state.load(Ordering::Acquire) { "codex" } else { "bonsai" };
                Some((json!({"provider_pacing_modes":{(provider):"hold"}}), json!({})))
            }));
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), None);
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("target")).unwrap();
        input["provider"] = json!("codex");
        input["model"] = json!("gpt-6.2-sol");
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        let now = at(NOW).timestamp_millis();
        service.request_run(id, now).unwrap();
        assert_eq!(service.tick(now).succeeded, 1);
        let thread = svc.get_thread("main-console").unwrap();
        assert_eq!(thread.messages[1].content, "codex:gpt-6.2-sol");
        assert_eq!(thread.provider, "bonsai");
        held.store(true, Ordering::Release);
        service.request_run(id, now + 1).unwrap();
        assert_eq!(service.tick(now + 1).failed, 1);
        assert_eq!(svc.get_thread("main-console").unwrap().messages.len(), 2);

        // The same explicit target on an interactive request stays bound to the thread.
        let web = WebHostConfig::default()
            .with_prompt_threads(svc.thread_store())
            .with_prompt_executor(Arc::new(EchoTarget));
        let response = crate::web_host_routes::respond_api_prompt_with_stores(
            None,
            br#"{"prompt":"ping","thread_id":"main-console","record_in_thread":true,"provider":"codex","model":"gpt-6.2-sol"}"#,
            &Snapshot { status: &json!({}), providers: &json!({}) },
            Some(&web),
            None,
            None,
            at(NOW),
        );
        assert_eq!(response.status, 200);
        assert_eq!(body(&response)["reply"], format!("bonsai:{}", thread.model));
    }

    #[test]
    fn schedule_busy_console_releases_claim_then_posts_once_with_private_executor() {
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let reply = Arc::new(Reply("done".into()));
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(reply.clone());
        let dispatcher = PromptExecutorScheduleDispatcher::new(reply)
            .with_cloud_fallback_snapshot(Arc::new(schedule_snapshot));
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
        let dispatcher = PromptExecutorScheduleDispatcher::new(reply)
            .with_cloud_fallback_snapshot(Arc::new(schedule_snapshot));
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
        let dispatcher = PromptExecutorScheduleDispatcher::new(reply)
            .with_cloud_fallback_snapshot(Arc::new(schedule_snapshot));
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
