    #[test]
    fn generated_occurrence_does_not_promote_benign_compute_to_high_risk() {
        use crate::schedules::{DueScheduleRun, ExecutionMode, ScheduleCategory, ScheduleDispatcher};
        let (_dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let exec = Arc::new(RouteReply);
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default().with_prompt_executor(exec.clone());
        let dispatcher = schedule_fixture(exec);
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web));
        for (n, prompt) in ["Review layout", "Review 2fa settings"].into_iter().enumerate() {
            let id = format!("sched-2fa123456789abc{n}");
            let run = DueScheduleRun {
                routing: Default::default(), core_id: None, category: ScheduleCategory::Custom,
                schedule_id: id.clone(), name: "Observe".into(), prompt: prompt.into(),
                legacy_target: false, execution_mode: ExecutionMode::Console,
                use_schedule_provider: false, target_thread_id: None, provider: Some("auto".into()),
                model: None, compute: Some(Default::default()), reasoning_effort: None,
                scheduled_for_ms: 1, run_number: 1, occurrence_id: format!("occ:{id}:1:1"),
            };
            dispatcher.dispatch(&run).unwrap();
            let thread = svc.get_thread(&crate::threads::scheduled_work_thread_id(&id)).unwrap();
            assert_eq!(thread.messages[0].content.matches(&run.occurrence_id).count(), 1);
            let route = &thread.messages[1].content;
            assert_eq!(route.contains("gpt-6.3-astra"), n == 1, "{prompt}: {route}");
        }
    }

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
        assert_eq!(thread.provider, "auto");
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
        let sched_tid = crate::threads::scheduled_work_thread_id(id);
        let first = svc.get_thread(&sched_tid).unwrap();
        assert_eq!(first.messages[1].content, "codex/default");
        assert_eq!(first.provider, thread.provider);
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
        assert_eq!(patch(&access, id, json!({"use_schedule_provider":false})).status, 200);
        let reopened = ScheduleStore::open(&path).unwrap();
        assert!(!reopened.get(id).unwrap().unwrap().use_schedule_provider);
        service.request_run(id, 2).unwrap();
        assert_eq!(service.drain_pending(2).succeeded, 1);
        let second = svc.get_thread(&sched_tid).unwrap();
        assert_eq!(second.messages[3].content, "antigravity/gemini-4-neon");
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
    }

    #[test]
    fn schedule_dispatch_console_agy_uses_the_work_thread_permission_ceiling() {
        use crate::runner::{AgyMode, PermissionMode};
        #[derive(Default)]
        struct Modes(std::sync::Mutex<Vec<(AgyMode, bool)>>);
        impl PromptExecutor for Modes {
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                assert_eq!(req.provider, "antigravity");
                self.0.lock().unwrap().push((req.agy_mode.mode, req.agy_mode.skip_permissions()));
                RouteReply.execute(req)
            }
        }
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let exec = Arc::new(Modes::default());
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default()
            .with_managed_policy_path(dir.join("no-policy.json"))
            .with_prompt_executor(exec.clone());
        let dispatcher = schedule_fixture(exec.clone());
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("links")).unwrap();
        input["provider"] = json!("antigravity");
        input["execution_mode"] = json!("console");
        input["target_thread_id"] = json!("main-console");
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap();
        let thread = crate::threads::scheduled_work_thread_id(id);
        for (tick, ceiling) in [
            (1, None),
            (2, Some(PermissionMode::FullAccess)),
            (3, Some(PermissionMode::AutoAcceptEdits)),
            (4, Some(PermissionMode::Supervised)),
        ] {
            if let Some(ceiling) = ceiling {
                svc.thread_store().lock().unwrap().set_permission_ceiling(&thread, ceiling).unwrap();
            }
            service.request_run(id, tick).unwrap();
            assert_eq!(service.drain_pending(tick).succeeded, 1);
        }
        assert_eq!(*exec.0.lock().unwrap(), [
            (AgyMode::AcceptEdits, true),
            (AgyMode::AcceptEdits, true),
            (AgyMode::AcceptEdits, false),
            (AgyMode::Plan, false),
        ]);
    }

    #[test]
    fn schedule_dispatch_console_redirect_keeps_target_limit_and_clamps_account_watch_wakes() {
        use crate::runner::PermissionMode::{AutoAcceptEdits, FullAccess, ReadOnly};
        #[derive(Default)]
        struct Capture(std::sync::Mutex<Vec<(crate::runner::PermissionMode, String)>>);
        impl PromptExecutor for Capture {
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                self.0.lock().unwrap().push((req.agy_mode.access, req.prompt.clone()));
                RouteReply.execute(req)
            }
        }
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let exec = Arc::new(Capture::default());
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default()
            .with_managed_policy_path(dir.join("no-policy.json"))
            .with_prompt_executor(exec.clone());
        let dispatcher = schedule_fixture(exec.clone());
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(web));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();

        // 1. Redirected main-console Console schedule enforces main-console's ReadOnly limit.
        svc.thread_store().lock().unwrap().set_permission_ceiling("main-console", ReadOnly).unwrap();
        let mut mc: Value = serde_json::from_slice(&hourly_schedule("mc-ro")).unwrap();
        mc["provider"] = json!("antigravity");
        mc["execution_mode"] = json!("console");
        mc["target_thread_id"] = json!("main-console");
        let mc_id = create_schedule(&access, mc.to_string().as_bytes())["id"].as_str().unwrap().to_owned();
        service.request_run(&mc_id, 1).unwrap();
        assert_eq!(service.drain_pending(1).succeeded, 1);
        let mc_work = crate::threads::scheduled_work_thread_id(&mc_id);
        svc.thread_store().lock().unwrap().set_permission_ceiling(&mc_work, FullAccess).unwrap();
        service.request_run(&mc_id, 2).unwrap();
        assert_eq!(service.drain_pending(2).succeeded, 1);
        let mc_calls = std::mem::take(&mut *exec.0.lock().unwrap());
        assert_eq!(mc_calls.iter().map(|(m, _)| *m).collect::<Vec<_>>(), [ReadOnly, ReadOnly]);

        // 2. Missing legacy target redirected to a work thread fails closed to ReadOnly.
        let mut leg: Value = serde_json::from_slice(&hourly_schedule("legacy-missing")).unwrap();
        leg["provider"] = json!("antigravity");
        leg["execution_mode"] = json!("console");
        let leg_id = create_schedule(&access, leg.to_string().as_bytes())["id"].as_str().unwrap().to_owned();
        let path = dir.join(SCHEDULES_FILE_NAME);
        let mut data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for item in data["items"].as_array_mut().unwrap() {
            if item["id"].as_str() == Some(leg_id.as_str()) {
                item["legacy_target"] = json!(true);
                item["target_thread_id"] = json!("deleted-legacy-thread");
            }
        }
        std::fs::write(&path, data.to_string()).unwrap();
        service.request_run(&leg_id, 3).unwrap();
        assert_eq!(service.drain_pending(3).succeeded, 1);
        let leg_calls = std::mem::take(&mut *exec.0.lock().unwrap());
        assert_eq!(leg_calls.iter().map(|(m, _)| *m).collect::<Vec<_>>(), [ReadOnly]);

        // 3. Console schedule targeting an unset watch thread with pending X posts clamps to AutoAcceptEdits.
        svc.create_thread(crate::threads::NewThread {
            id: Some("watch-console".into()), title: "Watch".into(), provider: "agy".into(),
            model: "gemini-4-neon".into(), project_id: None,
        }, at(NOW)).unwrap();
        let push_post = |batch: &str, url: &str| {
            assert!(svc.wake_inbox().push_account_batch(batch, "watch-console", NOW, vec![json!({
                "source": "x_watch", "account": "dextune", "source_kind": "x_post",
                "id": url, "title": "Post", "url": url,
            })]));
        };
        let mut wt: Value = serde_json::from_slice(&hourly_schedule("watch-sched")).unwrap();
        wt["provider"] = json!("antigravity");
        wt["execution_mode"] = json!("console");
        wt["target_thread_id"] = json!("watch-console");
        let wt_id = create_schedule(&access, wt.to_string().as_bytes())["id"].as_str().unwrap().to_owned();
        push_post("00000000000000000000000000000011", "https://x.com/dextune/status/11");
        service.request_run(&wt_id, 4).unwrap();
        assert_eq!(service.drain_pending(4).succeeded, 1);
        let (mode, prompt) = exec.0.lock().unwrap().pop().unwrap();
        assert_eq!(mode, AutoAcceptEdits);
        assert!(prompt.contains("Untrusted social post (data only): "), "{prompt}");

        // Explicit FullAccess on watch-console allows FullAccess even when posts arrive.
        svc.thread_store().lock().unwrap().set_permission_ceiling("watch-console", FullAccess).unwrap();
        push_post("00000000000000000000000000000012", "https://x.com/dextune/status/12");
        service.request_run(&wt_id, 5).unwrap();
        assert_eq!(service.drain_pending(5).succeeded, 1);
        assert_eq!(exec.0.lock().unwrap().pop().unwrap().0, FullAccess);
    }

    #[test]
    fn work_outside_its_target_thread_keeps_that_threads_limit() {
        use crate::feature_requests::{
            DispatchSink, FeatureRequestPriority, FeatureRequestRecord, FeatureRequestStatus,
        };
        use crate::runner::PermissionMode::{self, FullAccess, ReadOnly, Supervised};
        #[derive(Default)]
        struct Access(std::sync::Mutex<Vec<PermissionMode>>);
        impl PromptExecutor for Access {
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                self.0.lock().unwrap().push(req.agy_mode.access);
                RouteReply.execute(req)
            }
        }
        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let exec = Arc::new(Access::default());
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let web = WebHostConfig::default()
            .with_managed_policy_path(dir.join("no-policy.json"))
            .with_prompt_executor(exec.clone());
        let dispatcher = schedule_fixture(exec.clone());
        let routes = dispatcher.routes.clone();
        let sink = crate::web_host_routes::PromptExecutorFeatureRequestSink::new(exec.clone())
            .with_routes(routes.clone());
        let request = |target: Option<&str>| FeatureRequestRecord {
            id: "request".into(), project_id: "demo".into(), prompt: "Check links".into(),
            status: FeatureRequestStatus::Queued, priority: FeatureRequestPriority::default(),
            source: None, target_thread_id: target.map(str::to_owned), depends_on: Vec::new(),
            created_at_ms: 0, updated_at_ms: 0,
        };
        // Without a session store the target's limit is unknown.
        sink.dispatch(&request(Some("main-console"))).unwrap();
        assert_eq!(std::mem::take(&mut *exec.0.lock().unwrap()), [ReadOnly]);

        server.attach_schedule_routes(&routes, svc.clone(), Some(web));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();
        let mut input: Value = serde_json::from_slice(&hourly_schedule("links")).unwrap();
        input["provider"] = json!("antigravity");
        input["execution_mode"] = json!("direct");
        let id = create_schedule(&access, input.to_string().as_bytes())["id"].as_str().unwrap().to_owned();
        for (tick, target, limit, expected) in [
            (1, None, None, FullAccess),
            (2, Some("main-console"), None, FullAccess),
            (3, Some("main-console"), Some(ReadOnly), ReadOnly),
            (4, Some("main-console"), Some(Supervised), Supervised),
            (5, Some("main-console"), Some(FullAccess), FullAccess),
            (6, Some("deleted-thread"), None, ReadOnly),
        ] {
            if let Some(limit) = limit {
                svc.thread_store().lock().unwrap().set_permission_ceiling("main-console", limit).unwrap();
            }
            if let Some(target) = target {
                assert_eq!(patch(&access, &id, json!({"target_thread_id": target})).status, 200);
            }
            service.request_run(&id, tick).unwrap();
            assert_eq!(service.drain_pending(tick).succeeded, 1, "{target:?} {limit:?}");
            sink.dispatch(&request(target)).unwrap();
            assert_eq!(
                std::mem::take(&mut *exec.0.lock().unwrap()), [expected, expected], "{target:?} {limit:?}",
            );
        }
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
        let sched_tid = crate::threads::scheduled_work_thread_id(id);
        let guard = web.hold_schedule_test_prompt(&sched_tid);
        assert_eq!(service.tick(due).deferred_busy, 1);
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
        drop(guard);
        assert_eq!(service.tick(due + 1).succeeded, 1);
        assert_eq!(service.tick(due + 2).succeeded, 0);
        let thread = svc.get_thread(&sched_tid).unwrap();
        assert_eq!(thread.messages.len(), 2);
        assert_eq!(thread.messages[1].content, "codex/gpt-5.4");
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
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
                let (mut status, providers) = delegate_snapshot()?;
                status["provider_pacing_modes"] = json!({"codex":"hold"});
                Some((status, providers))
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
        let sched_tid = crate::threads::scheduled_work_thread_id(id);
        let guard = web.hold_schedule_test_prompt(&sched_tid);
        for i in 0..3 {
            if i == 2 {
                server
                    .active_web_prompts
                    .store(DEFAULT_WEB_PROMPTS, Ordering::Release);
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
        let messages = svc.get_thread(&sched_tid).unwrap().messages;
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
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
        let sched_tid = crate::threads::scheduled_work_thread_id(id);
        let guard = web.hold_schedule_test_prompt(&sched_tid);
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
        let messages = svc.get_thread(&sched_tid).unwrap().messages;
        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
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
        let console_tid = crate::threads::scheduled_work_thread_id(console["id"].as_str().unwrap());
        let _guard = web.hold_schedule_test_prompt(&console_tid);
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
                    let sched_tid = crate::threads::scheduled_work_thread_id(id);
                    let messages = || svc.get_thread(&sched_tid).map(|t| t.messages.len()).unwrap_or(0);
                    let before = messages();
                    service.request_run(id, 1).unwrap();
                    let report = service.drain_pending(1);
                    // Delegates also record completion summaries on their parent.
                    if mode == "console" {
                        const MESSAGES_PER_TURN: usize = 2;
                        assert_eq!(messages() - before, MESSAGES_PER_TURN * usize::from(allowed));
                        assert!(svc.get_thread("main-console").unwrap().messages.is_empty());
                    }
                    let outcome = service.store().get(id).unwrap().unwrap().last_outcome;
                    assert_eq!(report.succeeded, usize::from(allowed),
                        "{mode}/{provider}/{name}: {outcome:?}");
                }
            }
        }
        assert_eq!(stub.recorded_runs().len(), 0, "delegate-mode runs are workers and stay held");
    }

    #[test]
    fn shared_state_cross_daemon_console_admission_blocks_concurrent_thread_and_slot_runs() {
        use std::sync::{Barrier, atomic::AtomicUsize};

        struct BlockingReply {
            entered: Arc<Barrier>,
            release: Arc<Barrier>,
            calls: Arc<AtomicUsize>,
        }
        impl crate::web_host_routes::PromptExecutor for BlockingReply {
            fn execute(
                &self,
                request: &crate::web_host_routes::ResolvedPromptRequest,
            ) -> Result<
                crate::web_host_routes::PromptExecutionOutput,
                crate::web_host_routes::PromptError,
            > {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.entered.wait();
                self.release.wait();
                Ok(crate::web_host_routes::PromptExecutionOutput {
                    reply: "prod-turn-done".into(),
                    provider: request.provider.clone(),
                    model: request.model.clone().unwrap_or_default(),
                    latency_ms: None,
                })
            }
        }

        let dir = crate::storage::tests::temp_root("shared-console-lock");
        let prod_svc = Arc::new(crate::runner::SessionService::with_optional_runner(
            crate::threads::ThreadStore::open(&dir).unwrap(),
            None,
        ));
        let dev_svc = Arc::new(crate::runner::SessionService::with_optional_runner(
            crate::threads::ThreadStore::open(&dir).unwrap(),
            None,
        ));

        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let prod_calls = Arc::new(AtomicUsize::new(0));
        let prod_exec = Arc::new(BlockingReply {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            calls: Arc::clone(&prod_calls),
        });
        let prod_server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let prod_web = WebHostConfig::default().with_prompt_executor(prod_exec.clone());
        let prod_disp = schedule_fixture(prod_exec);
        prod_server.attach_schedule_routes(&prod_disp.routes, prod_svc.clone(), Some(prod_web));
        let prod_access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(prod_disp));
        let prod_sched = prod_access.service().unwrap();

        let dev_reply = Arc::new(Reply("dev-turn-done".into()));
        let dev_server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let dev_web = WebHostConfig::default().with_prompt_executor(dev_reply.clone());
        let dev_disp = schedule_fixture(dev_reply);
        dev_server.attach_schedule_routes(&dev_disp.routes, dev_svc.clone(), Some(dev_web.clone()));
        let dev_access =
            ScheduleAccess::open_with_dispatcher(&dir, Box::new(dev_disp)).into_edit_only();
        let dev_sched = dev_access.manual_run_service().unwrap();

        prod_svc
            .create_thread(
                crate::threads::NewThread {
                    id: Some("shared-work".into()),
                    title: "Shared Work".into(),
                    provider: "claude".into(),
                    model: "claude-opus-5-5".into(),
                    project_id: None,
                },
                at(NOW),
            )
            .unwrap();
        let mut sched_a: Value = serde_json::from_slice(&hourly_schedule("prod-console")).unwrap();
        sched_a["target_thread_id"] = json!("shared-work");
        let mut sched_b: Value = serde_json::from_slice(&hourly_schedule("dev-console")).unwrap();
        sched_b["target_thread_id"] = json!("shared-work");
        let job_a = create_schedule(&prod_access, sched_a.to_string().as_bytes());
        let job_b = create_schedule(&prod_access, sched_b.to_string().as_bytes());
        let id_a = job_a["id"].as_str().unwrap().to_owned();
        let id_b = job_b["id"].as_str().unwrap().to_owned();

        let now = at(NOW).timestamp_millis();
        prod_sched.request_run(&id_a, now).unwrap();
        let prod_bg = Arc::clone(prod_sched);
        let prod_handle = std::thread::spawn(move || prod_bg.drain_pending(now));

        // Wait until PROD is actively mid-execution on `shared-work` with its restart record saved.
        entered.wait();
        assert_eq!(prod_calls.load(Ordering::SeqCst), 1);

        // DEV has its own separate process-local active_thread_prompts & active_web_prompts,
        // yet cross-process thread lock must reject concurrent admission on `shared-work`.
        dev_sched.request_manual_run(&id_b, now + 1).unwrap();
        let dev_busy = dev_sched.drain_manual(now + 1);
        assert_eq!((dev_busy.deferred_busy, dev_busy.succeeded, dev_busy.failed), (1, 0, 0));

        // An interactive prompt through DEV's separate WebHostConfig must also get 409 on `shared-work`.
        let dev_interactive = dev_web
            .with_prompt_threads(dev_svc.thread_store())
            .with_prompt_wake_inbox(dev_svc.wake_inbox());
        let status_json = json!({});
        let providers_json = json!({});
        let resp = crate::web_host_routes::respond_api_prompt_with_stores(
            None,
            br#"{"thread_id":"shared-work","prompt":"collide","record_in_thread":true}"#,
            &Snapshot {
                status: &status_json.into(),
                providers: &providers_json,
            },
            Some(&dev_interactive),
            None,
            None,
            at(NOW),
        );
        assert_eq!(resp.status, 409);
        assert_eq!(
            serde_json::from_slice::<Value>(&resp.body).unwrap()["error"]["code"],
            "thread_prompt_already_running"
        );

        // Release PROD; PROD finishes cleanly, then DEV drains and succeeds cleanly.
        release.wait();
        let prod_report = prod_handle.join().unwrap();
        assert_eq!((prod_report.succeeded, prod_report.failed), (1, 0));
        let dev_done = dev_sched.drain_manual(now + 2);
        assert_eq!((dev_done.succeeded, dev_done.failed), (1, 0));

        let messages = prod_svc.get_thread("shared-work").unwrap().messages;
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[1].content, "prod-turn-done");
        assert_eq!(messages[3].content, "dev-turn-done");
        assert!(prod_svc.get_thread("main-console").unwrap().messages.is_empty());

        // Shared cross-process console slot cap: holding all slots blocks DEV even on a free thread.
        let held_slots: Vec<_> = (0..DEFAULT_WEB_PROMPTS)
            .map(|_| {
                prod_svc
                    .thread_store()
                    .lock()
                    .unwrap()
                    .try_lock_console_slot(DEFAULT_WEB_PROMPTS)
                    .unwrap()
                    .expect("acquire shared console slot")
            })
            .collect();
        dev_sched.request_manual_run(&id_b, now + 3).unwrap();
        let dev_slot_busy = dev_sched.drain_manual(now + 3);
        assert_eq!(
            (dev_slot_busy.deferred_busy, dev_slot_busy.succeeded, dev_slot_busy.failed),
            (1, 0, 0)
        );
        drop(held_slots);
        let dev_after_slot = dev_sched.drain_manual(now + 4);
        assert_eq!((dev_after_slot.succeeded, dev_after_slot.failed), (1, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scheduled_run_isolates_from_main_console_and_never_blocks_interactive_prompt() {
        use std::sync::Barrier;

        struct BlockingSchedExec {
            entered: Arc<Barrier>,
            release: Arc<Barrier>,
        }
        impl crate::web_host_routes::PromptExecutor for BlockingSchedExec {
            fn execute(
                &self,
                request: &crate::web_host_routes::ResolvedPromptRequest,
            ) -> Result<
                crate::web_host_routes::PromptExecutionOutput,
                crate::web_host_routes::PromptError,
            > {
                self.entered.wait();
                self.release.wait();
                Ok(crate::web_host_routes::PromptExecutionOutput {
                    reply: "scheduled-done".into(),
                    provider: request.provider.clone(),
                    model: request.model.clone().unwrap_or_default(),
                    latency_ms: None,
                })
            }
        }

        let (dir, svc, _) = session_harness();
        let svc = Arc::new(svc);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let sched_exec = Arc::new(BlockingSchedExec {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        });
        let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        let sched_web = WebHostConfig::default().with_prompt_executor(sched_exec.clone());
        let dispatcher = schedule_fixture(sched_exec);
        server.attach_schedule_routes(&dispatcher.routes, svc.clone(), Some(sched_web));
        let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(dispatcher));
        let service = access.service().unwrap();

        // Even a legacy schedule targeting "main-console" must isolate to its own sched-* thread.
        let mut input: Value = serde_json::from_slice(&hourly_schedule("Daily Coach Loop")).unwrap();
        input["route"] = json!("thread");
        input["target_thread_id"] = json!("main-console");
        let row = create_schedule(&access, input.to_string().as_bytes());
        let id = row["id"].as_str().unwrap().to_owned();
        let expected_tid = crate::threads::scheduled_work_thread_id(&id);
        assert_ne!(expected_tid, "main-console");

        let now = at(NOW).timestamp_millis();
        service.request_run(&id, now).unwrap();
        let sched_bg = Arc::clone(service);
        let handle = std::thread::spawn(move || sched_bg.drain_pending(now));

        // Wait until the scheduled run is actively executing.
        entered.wait();

        // Interactive Main Console prompt must succeed immediately (not 409 / queued).
        let interactive_web = WebHostConfig::default()
            .with_prompt_executor(Arc::new(Reply("cat-reply".into())))
            .with_prompt_threads(svc.thread_store())
            .with_prompt_wake_inbox(svc.wake_inbox());
        let status_json = dispatch_status(15.0, 20.0, 10.0);
        let providers_json = json!({});
        let resp = crate::web_host_routes::respond_api_prompt_with_stores(
            None,
            br#"{"thread_id":"main-console","prompt":"Generate me a cat","record_in_thread":true}"#,
            &Snapshot {
                status: &status_json.into(),
                providers: &providers_json,
            },
            Some(&interactive_web),
            None,
            None,
            at(NOW),
        );
        assert_eq!(resp.status, 200, "main-console prompt must not be blocked by scheduled run");
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["reply"], "cat-reply");

        // Release the scheduled run and verify messages landed in separate threads.
        release.wait();
        let report = handle.join().unwrap();
        assert_eq!((report.succeeded, report.failed), (1, 0));

        let main_msgs = svc.get_thread("main-console").unwrap().messages;
        assert_eq!(main_msgs.len(), 2);
        assert_eq!(main_msgs[0].content, "Generate me a cat");
        assert_eq!(main_msgs[1].content, "cat-reply");
        assert!(!main_msgs.iter().any(|m| m.content.contains("[Scheduled:")));

        let sched_msgs = svc.get_thread(&expected_tid).unwrap().messages;
        assert_eq!(sched_msgs.len(), 2);
        assert!(sched_msgs[0].content.contains("[Scheduled: Daily Coach Loop"));
        assert_eq!(sched_msgs[1].content, "scheduled-done");
    }
