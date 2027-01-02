// Keep dispatcher tests independent of concurrent host builds.
impl PromptExecutorScheduleDispatcher {
    pub(crate) fn with_schedule_test_memory(mut self) -> Self {
        const TOTAL: u64 = 100;
        const AVAILABLE: u64 = 40;
        self.memory_fn = || crate::host::snapshot_from_bytes(TOTAL, AVAILABLE);
        self
    }
}

mod schedule_admission_tests {
    use super::*;
    use crate::schedules::{ExecutionMode, ScheduleDispatcher};
    use fw_core::policy_eval::compute::{ComputeContext, Phase, REPLAN_STALL_COUNT};

    fn target() -> crate::schedules::DueScheduleRun {
        let mut run = schedule_run_for_fallback_test();
        run.name = "Neon".into();
        run.compute = Some(ComputeContext {
            phase: Phase::Build,
            ..Default::default()
        });
        run
    }

    #[test]
    fn direct_auto_ml_isolation_covers_preferred_pin_and_reselection() {
        use crate::storage::tests::temp_root;
        use crate::toggles::{TogglePatch, ToggleStore};

        let root = temp_root("schedule-ml-isolation");
        let store = ToggleStore::new(&root);
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_toggle_store(store.clone())
            .with_schedule_test_memory()
            .with_now_fn(fixed_now)
            .with_cloud_fallback_snapshot(cloud_snapshot_for_test());
        let mut run = schedule_run_for_fallback_test();
        run.prompt = "Review embeddings".into();
        dispatcher.dispatch(&run).unwrap();
        let mut patch = TogglePatch {
            default_schedule_provider: Some("claude".into()),
            ..Default::default()
        };
        store.apply_patch(&patch, 100).unwrap();
        dispatcher.dispatch(&run).unwrap();
        patch.safety_guardrails = Some(serde_json::from_value(
            json!({"claude_ml_context_isolation": false}),
        ).unwrap());
        store.apply_patch(&patch, 101).unwrap();
        dispatcher.dispatch(&run).unwrap();
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 3);
        for call in &calls[..2] {
            if call.provider == "claude" { assert_eq!(call.model.as_deref(), Some("claude-opus-5-6")); }
            assert!(crate::runner::targets::ml_target(
                &call.provider,
                call.model.as_deref().unwrap_or_default()
            ));
        }
        assert_eq!(calls[2].provider, "claude");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ml_isolation_checks_all_schedule_pins() {
        let dir = crate::storage::tests::TempDir::new("pin-ml");
        let store = crate::toggles::ToggleStore::new(dir.path());
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_toggle_store(store.clone()).with_schedule_test_memory()
            .with_now_fn(fixed_now).with_cloud_fallback_snapshot(cloud_snapshot_for_test());
        let mut run = schedule_run_for_fallback_test();
        run.prompt = "Review Qwen embeddings".into();
        let (status, mut providers) = cloud_snapshot_for_test()().unwrap();
        providers["antigravity_claude"] = json!({"available":true});
        for phase in ["default", "enabled", "corrupt", "off"] {
            if phase == "enabled" {
                store.apply_patch(&serde_json::from_value(json!({
                    "safety_guardrails":{"claude_ml_context_isolation":true}
                })).unwrap(), 0).unwrap();
            }
            if phase == "off" {
                fs::remove_file(dir.path().join(crate::toggles::TOGGLES_FILE_NAME)).unwrap();
                store.apply_patch(&serde_json::from_value(json!({
                    "safety_guardrails":{"claude_ml_context_isolation":false}
                })).unwrap(), 1).unwrap();
            } else if phase == "corrupt" {
                fs::write(dir.path().join(crate::toggles::TOGGLES_FILE_NAME), "{").unwrap();
            }
            let mut policy = AutoRoutePolicy::default();
            policy.set_task_context(&run.prompt, &[]);
            policy.sync_ml_isolation(store.load().ok().as_ref());
            for (provider, model) in [("agy", "claude-opus-5-5"), ("codex", "ClAuDe-SoNnEt-5-5")] {
                let mut pinned = run.clone();
                pinned.execution_mode = ExecutionMode::Direct;
                pinned.provider = Some(provider.into());
                pinned.model = Some(model.into());
                let result = dispatcher.dispatch(&pinned);
                let mut calls = exec.recorded.lock().unwrap();
                if phase == "off" {
                    result.unwrap();
                    let call = calls.pop().unwrap();
                    assert_eq!((call.provider.as_str(), call.model.as_deref()), (provider, Some(model)));
                } else {
                    assert_eq!(result.unwrap_err(), "claude_ml_context_excluded");
                }
                assert!(calls.is_empty());
            }
            for name in ["qwen4", "colab", "bonsai"] {
                run.provider = Some(name.into());
                let result = dispatcher.dispatch(&run);
                if phase == "off" {
                    result.unwrap();
                } else {
                    assert_eq!(result.unwrap_err(), "ml_provider_excluded", "{phase} {name}");
                }
            }
            for (name, model) in [("antigravity_claude", "claude-opus-5-5"),
                ("agy", "claude-opus-5-5"), ("codex", "gpt-6.2-sol")] {
                let result = schedule_runner::admission::admit_pin(
                    &Snapshot { status: &status.clone().into(), providers: &providers }, name, Some(model), None,
                    &policy, store.load().ok().as_ref(), phase == "corrupt", ComputeContext::default(), false, None, fixed_now());
                if phase == "off" {
                    result.unwrap();
                } else {
                    let code = if name == "codex" { "ml_provider_excluded" } else { "claude_ml_context_excluded" };
                    assert_eq!(result.unwrap_err(), code, "{phase} {name}");
                }
            }
        }
        assert_eq!(exec.recorded.lock().unwrap().len(), 3);
    }

    #[test]
    fn pins_require_a_snapshot_before_any_execution_mode() {
        let exec = Arc::new(StubPromptExecutor::new("unexpected"));
        let dispatcher =
            PromptExecutorScheduleDispatcher::new(exec.clone()).with_schedule_test_memory();
        let mut run = target();
        run.provider = Some("codex".into());
        for mode in [
            ExecutionMode::Console,
            ExecutionMode::Delegate,
            ExecutionMode::Direct,
        ] {
            run.execution_mode = mode;
            run.use_schedule_provider = mode == ExecutionMode::Console;
            assert_eq!(
                dispatcher.dispatch(&run).unwrap_err(),
                "schedule_snapshot_unavailable"
            );
        }
        assert!(exec.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn pacing_exemption_cannot_revive_an_unusable_provider() {
        for case in [
            "hold", "saved_cap", "reserve", "cap", "stale", "unknown", "disabled", "auth", "missing", "critical",
        ] {
            let exec = Arc::new(StubPromptExecutor::new("ok"));
            let (mut status, mut providers) = cloud_snapshot_for_test()().unwrap();
            // Disable other providers so quota-exhausted pins cannot fall back to another provider.
            providers["claude"]["enabled"] = json!(false);
            providers["antigravity"] = json!({ "enabled": false });
            match case {
                "saved_cap" => status["provider_worker_caps"]["codex"] = json!([5.0, 5.0]),
                "reserve" => status["meters"]["codex"]["five_hour"]["pct"] = json!(90),
                "cap" => status["meters"]["codex"]["weekly"]["pct"] = json!(100),
                _ => status["provider_pacing_modes"]["openai"] = json!("hold"),
            }
            match case {
                "stale" => status["meters"]["codex"]["stale"] = json!(true),
                "unknown" => status["meters"]["codex"] = Value::Null,
                "disabled" => providers["codex"]["enabled"] = json!(false),
                "auth" => providers["codex"]["authenticated"] = json!(false),
                "missing" => providers["openai"]["available"] = json!(false),
                "critical" => status["ram_used_pct"] = json!(99),
                _ => {}
            }
            // Orchestrators bypass holds and saved caps, but still need usable quota.
            let allowed = matches!(case, "hold" | "saved_cap");
            let pin = schedule_runner::admission::admit_pin(
                &Snapshot { status: &status.clone().into(), providers: &providers },
                "codex",
                None,
                None,
                &AutoRoutePolicy::default(),
                None,
                false,
                target().compute.unwrap(),
                true,
                None,
                fixed_now(),
            );
            assert_eq!(pin.is_ok(), allowed, "orchestrator/{case}: {pin:?}");
            let mut dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
                .with_schedule_test_memory()
                .with_now_fn(fixed_now)
                .with_cloud_fallback_snapshot(Arc::new(move || {
                    Some((status.clone(), providers.clone()))
                }));
            dispatcher.memory_fn = || None;
            for provider in ["auto", "codex"] {
                let mut run = target();
                run.provider = Some(provider.into());
                // A Direct run named "Neon" is a worker: held in every case.
                assert!(dispatcher.dispatch(&run).is_err(), "{provider}/{case}");
            }
            assert!(exec.recorded.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn scheduled_pin_checks_discovery_even_when_configured() {
        use crate::dispatch_eval::{ASTRA_MODEL, effort_matrix::with_low_only_offer};
        let (status, mut providers) = cloud_snapshot_for_test()().unwrap();
        providers["codex"]["models"] = json!([ASTRA_MODEL]);
        providers["antigravity"] = json!({"enabled":true});
        let admit = |provider, model, level| schedule_runner::admission::admit_pin(
            &Snapshot { status: &status.clone().into(), providers: &providers },
            provider, Some(model), level, &AutoRoutePolicy::default(), None, false,
            ComputeContext::default(), false, None, fixed_now(),
        );
        with_low_only_offer(ProviderKind::Codex, ASTRA_MODEL, || {
            assert_eq!(admit("codex", ASTRA_MODEL, Some("high")).unwrap_err(), "scheduled_model_unavailable");
            assert_eq!(admit("codex", ASTRA_MODEL, Some("low")).unwrap().as_deref(), Some(ASTRA_MODEL));
        });
        with_low_only_offer(ProviderKind::Antigravity, "gemini-4-neon", || {
            let pin = "gemini-4-neon-xhigh";
            assert_eq!(admit("agy", pin, None).unwrap_err(), "scheduled_model_unavailable");
            assert!(admit("agy", pin, Some("low")).is_ok());
            assert!(admit("agy", "gemini-4-neon-LOW", None).is_ok());
        });
    }

    #[test]
    fn blind_pin_uses_the_selected_reviewer_family() {
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let admit = |author| schedule_runner::admission::admit_pin(
            &Snapshot { status: &status.clone().into(), providers: &providers },
            "claude", None, None, &AutoRoutePolicy::default(), None, false,
            ComputeContext { blind_review: true, author_provider: Some(author), ..Default::default() },
            false, None, fixed_now(),
        );
        admit(ProviderKind::Codex).unwrap();
        assert!(admit(ProviderKind::Claude).is_err());
    }

    #[test]
    fn pin_never_overrides_blind_review_or_forbidden_models() {
        let exec = Arc::new(StubPromptExecutor::new("unexpected"));
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_schedule_test_memory()
            .with_cloud_fallback_snapshot(cloud_snapshot_for_test())
            .with_now_fn(fixed_now);
        let mut run = target();
        run.provider = Some("codex".into());
        for author_provider in [None, Some(ProviderKind::Codex)] {
            run.compute = Some(ComputeContext {
                blind_review: true,
                author_provider,
                ..Default::default()
            });
            assert!(dispatcher.dispatch(&run).is_err());
        }
        run.compute = None;
        run.model = Some("gemini-4-blocked".into());
        assert_eq!(dispatcher.dispatch(&run).unwrap_err(), "forbidden_model");
        assert!(exec.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn schedule_auto_skips_inherited_claude_above_the_managed_ceiling() {
        let root = temp_dir("scheduled-ceiling");
        let store = ThreadStore::open(&root).unwrap();
        let thread = store.create_thread(crate::threads::NewThread {
            id: Some("restricted".into()), title: "restricted".into(), provider: "claude".into(),
            model: "claude-sonnet-5-5".into(), project_id: None,
        }, fixed_now()).unwrap();
        let exec = Arc::new(ModelRecordingExecutor { calls: Mutex::new(vec![]), missing: vec![] });
        let policy = root.join("policy.json");
        write_ceiling_policy(&policy, "approval-required");
        let mut cfg = WebHostConfig::new().with_managed_policy_path(policy)
            .with_prompt_threads(Arc::new(Mutex::new(store)))
            .with_prompt_executor(exec.clone()).for_schedule();
        cfg.schedule_auto = true;
        let (status, mut providers) = cloud_snapshot_for_test()().unwrap();
        providers["antigravity"] = json!({"enabled":false});
        let payload = json!({"thread_id":thread.id,"prompt":"ping","record_in_thread":true});
        let raw = http_post("/v1/prompt", payload.to_string().as_bytes(), "");
        let response = route_with_web_host(&raw, &Snapshot { status:&status.into(), providers:&providers },
            &cfg, None, fixed_now());
        assert_eq!(response.status, 200, "{:?}", parse_json_body(&response));
        assert_eq!(exec.calls.lock().unwrap()[0].0, "codex");
    }

    #[test]
    fn replan_does_not_probe_or_execute() {
        let dispatcher =
            PromptExecutorScheduleDispatcher::new(Arc::new(StubPromptExecutor::new("unexpected")))
                .with_cloud_fallback_snapshot(Arc::new(|| panic!("unexpected probe")));
        let mut run = target();
        run.compute.as_mut().unwrap().stall_count = REPLAN_STALL_COUNT;
        assert_eq!(dispatcher.dispatch(&run).unwrap_err(), "replan_required");
    }

    #[test]
    fn codex_schedule_promotes_ml_model_and_never_fails_ml_provider_excluded() {
        let exec = Arc::new(StubPromptExecutor::new("bench ok"));
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_schedule_test_memory()
            .with_now_fn(fixed_now)
            .with_cloud_fallback_snapshot(cloud_snapshot_for_test());
        for model in [None, Some("gpt-6.2-sol".to_owned())] {
            let mut run = schedule_run_for_fallback_test();
            run.name = "Robotic Speed & Efficiency Improvement Loop".into();
            run.provider = Some("codex".into());
            run.model = model;
            run.execution_mode = ExecutionMode::Direct;
            run.prompt = "Benchmark RAG embeddings and local LLM Qwen latency".into();
            let reply = dispatcher.dispatch(&run).expect("codex ML schedule must succeed");
            assert!(reply.contains("bench ok"), "unexpected reply: {reply}");
        }
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for call in calls.iter() {
            assert_eq!(call.provider, "codex");
            assert_eq!(call.model.as_deref(), Some(crate::dispatch_eval::ASTRA_MODEL));
        }
    }

    #[test]
    fn stale_telemetry_defers_and_recovers_or_fails_closed_on_timeout() {
        use crate::schedules::{
            OccurrenceStatus, ScheduleService, ScheduleStore, STALE_TELEMETRY,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct StaleThenFresh {
            attempts: AtomicUsize,
            recover_after: usize,
        }
        impl ScheduleDispatcher for StaleThenFresh {
            fn durable_claim(&self) -> bool {
                true
            }
            fn dispatch(&self, _run: &crate::schedules::DueScheduleRun) -> Result<String, String> {
                let n = self.attempts.fetch_add(1, Ordering::SeqCst);
                if n < self.recover_after {
                    Err(STALE_TELEMETRY.into())
                } else {
                    Ok("recovered-after-refresh".into())
                }
            }
        }

        // Case 1: stale on first tick (e.g. post-reboot), fresh after retry delay -> succeeds.
        let root1 = temp_dir("stale-telemetry-recover");
        let store1 = ScheduleStore::open(root1.join("schedules.json")).unwrap();
        let svc1 = ScheduleService::new(
            store1,
            Box::new(StaleThenFresh { attempts: AtomicUsize::new(0), recover_after: 1 }),
        );
        let sched1 = svc1
            .store()
            .create(
                serde_json::from_value(json!({
                    "name": "Robotic Speed & Efficiency Improvement Loop",
                    "prompt": "check",
                    "cadence": {"kind": "interval", "interval_secs": 3600},
                    "provider": "codex"
                }))
                .unwrap(),
                1_000,
            )
            .unwrap();
        let clock = svc1.test_admission_clock();
        svc1.request_run(&sched1.id, 1_000).unwrap();
        let t1 = svc1.tick(1_000);
        assert_eq!(t1.deferred_busy, 1);
        assert_eq!(t1.failed, 0);
        assert_eq!(t1.succeeded, 0);
        assert_eq!(
            svc1.store().get(&sched1.id).unwrap().unwrap().run_history[0].status,
            OccurrenceStatus::Pending
        );
        // Before 15s backoff elapses, still deferred (not retried yet).
        clock.advance(14_999);
        let t2 = svc1.tick(700_000);
        assert_eq!(t2.succeeded, 0);
        assert_eq!(t2.failed, 0);
        // After 15s backoff, retries and succeeds.
        clock.advance(1);
        let t3 = svc1.tick(1_001);
        assert_eq!(t3.succeeded, 1);
        assert_eq!(t3.failed, 0);
        let done = svc1.store().get(&sched1.id).unwrap().unwrap();
        assert_eq!(done.run_history[0].status, OccurrenceStatus::Succeeded);
        assert_eq!(done.last_outcome.as_deref(), Some("recovered-after-refresh"));

        // Case 2: telemetry never recovers -> fails closed once deferral timeout elapses.
        let root2 = temp_dir("stale-telemetry-fail-closed");
        let store2 = ScheduleStore::open(root2.join("schedules.json")).unwrap();
        let svc2 = ScheduleService::new(
            store2,
            Box::new(StaleThenFresh { attempts: AtomicUsize::new(0), recover_after: usize::MAX }),
        );
        let sched2 = svc2
            .store()
            .create(
                serde_json::from_value(json!({
                    "name": "Stale Forever",
                    "prompt": "check",
                    "cadence": {"kind": "interval", "interval_secs": 3600},
                    "provider": "codex"
                }))
                .unwrap(),
                1_000,
            )
            .unwrap();
        let clock = svc2.test_admission_clock();
        svc2.request_run(&sched2.id, 1_000).unwrap();
        assert_eq!(svc2.tick(1_000).deferred_busy, 1);
        clock.advance(SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as u64);
        let t_fail = svc2.tick(1_000);
        assert_eq!(t_fail.failed, 1);
        assert_eq!(
            svc2.store().get(&sched2.id).unwrap().unwrap().run_history[0].status,
            OccurrenceStatus::Failed
        );
    }

    #[test]
    fn schedule_admission_honors_toggle_holds_and_burn_overlays() {
        use crate::toggles::{TogglePatch, ToggleStore};

        let dir = crate::storage::tests::TempDir::new("sched-toggle-holds");
        let toggles = ToggleStore::new(dir.path());
        toggles
            .apply_patch(
                &serde_json::from_value::<TogglePatch>(json!({
                    "default_schedule_provider": "codex",
                    "provider_pacing": { "codex": { "mode": "hold" } }
                }))
                .unwrap(),
                10,
            )
            .unwrap();
        let state = toggles.load().unwrap();
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        // Status itself has no hold, but toggles.json holds codex -> admit_pin must reject.
        assert_eq!(
            schedule_runner::admission::admit_pin(
                &Snapshot { status: &status.clone().into(), providers: &providers },
                "codex",
                None,
                None,
                &AutoRoutePolicy::default(),
                Some(&state),
                false,
                ComputeContext::default(),
                false,
                None,
                fixed_now(),
            )
            .unwrap_err(),
            "scheduled_thread_provider_unavailable"
        );
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let status_c = status.clone();
        let providers_c = providers.clone();
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_toggle_store(toggles.clone())
            .with_schedule_test_memory()
            .with_now_fn(fixed_now)
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status_c.clone(), providers_c.clone()))));

        // Explicit pin to toggle-held provider fails pre-admission without calling executor.
        let mut pinned = schedule_run_for_fallback_test();
        pinned.provider = Some("codex".into());
        assert_eq!(
            dispatcher.dispatch(&pinned).unwrap_err(),
            "scheduled_thread_provider_unavailable"
        );
        assert!(exec.recorded.lock().unwrap().is_empty());

        // Auto schedule with held default_schedule_provider falls back to another CLI.
        let auto_run = schedule_run_for_fallback_test();
        dispatcher.dispatch(&auto_run).unwrap();
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_ne!(calls[0].provider, "codex");
        drop(calls);

        // Toggle mode="burn" overrides a stale status.json hold identically to /v1/prompt.
        let mut stale_held = status.clone();
        stale_held["provider_pacing_modes"]["codex"] = json!("hold");
        toggles
            .apply_patch(
                &serde_json::from_value::<TogglePatch>(json!({
                    "provider_pacing": { "codex": { "mode": "burn" } }
                }))
                .unwrap(),
                20,
            )
            .unwrap();
        let burn_state = toggles.load().unwrap();
        schedule_runner::admission::admit_pin(
            &Snapshot { status: &stale_held.clone().into(), providers: &providers },
            "codex",
            None,
            None,
            &AutoRoutePolicy::default(),
            Some(&burn_state),
            false,
            ComputeContext::default(),
            false,
            None,
            fixed_now(),
        )
        .expect("burn toggle must override stale snapshot hold");

        // Pre-reset burn window in toggles.json is overlaid identically to /v1/prompt,
        // prioritizing codex in auto_cli when its 5h window is close to reset.
        let mut pace_status = status;
        pace_status["meters"]["codex"]["five_hour"] = json!({
            "pct": 80.0,
            "resets_at": (fixed_now() + chrono::Duration::minutes(30)).to_rfc3339()
        });
        pace_status["meters"]["codex"]["weekly"] = json!({
            "pct": 50.0,
            "window_min": 10080,
            "resets_at": (fixed_now() + chrono::Duration::hours(48)).to_rfc3339()
        });
        let without_window = schedule_runner::admission::auto_cli(
            &pace_status.clone().into(),
            &providers,
            None,
            false,
            None,
            false,
            fixed_now(),
            &AutoRoutePolicy::default(),
        );
        assert_ne!(
            without_window.as_ref().map(|route| route.provider.as_str()),
            Some("codex"),
            "without pre-reset burn window, healthier peer should outrank 80% codex"
        );
        toggles
            .apply_patch(
                &serde_json::from_value::<TogglePatch>(json!({
                    "provider_pacing": { "codex": { "mode": "normal", "pre_reset_burn_window_mins": 60 } }
                }))
                .unwrap(),
                30,
            )
            .unwrap();
        let window_state = toggles.load().unwrap();
        let with_window = schedule_runner::admission::auto_cli(
            &pace_status.clone().into(),
            &providers,
            Some(&window_state),
            false,
            None,
            false,
            fixed_now(),
            &AutoRoutePolicy::default(),
        );
        assert_eq!(
            with_window.as_ref().map(|route| route.provider.as_str()),
            Some("codex"),
            "pre-reset burn window toggle must prioritize codex identically to /v1/prompt"
        );
    }

    #[test]
    fn schedule_auto_falls_back_when_project_only_sets_target_provider() {
        let dir = crate::storage::tests::TempDir::new("sched-target-fallback");
        let store = ThreadStore::open(dir.path()).unwrap();
        let feed = store.ensure_project_thread("demo", Some("Demo")).unwrap();
        fs::write(
            dir.path().join("projects.json"),
            json!([{
                "id": "demo",
                "orchestrator_thread_id": feed.id,
                "target": { "provider": "codex", "model": "gpt-6.3-astra", "effort": "high" }
            }])
            .to_string(),
        )
        .unwrap();
        let toggles = crate::toggles::ToggleStore::new(dir.path());
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "provider_pacing": { "codex": { "mode": "hold" } }
                }))
                .unwrap(),
                1,
            )
            .unwrap();
        let exec = Arc::new(ModelRecordingExecutor {
            calls: Mutex::new(vec![]),
            missing: vec![],
        });
        let mut cfg = WebHostConfig::new()
            .with_prompt_threads(Arc::new(Mutex::new(store)))
            .with_prompt_executor(exec.clone())
            .for_schedule();
        cfg.task_routing_toggles = Some(toggles);
        cfg.schedule_auto = true;
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let payload = json!({
            "thread_id": feed.id,
            "prompt": "Summarize today's commits",
            "provider": "auto",
            "record_in_thread": true
        });
        let raw = http_post("/v1/prompt", payload.to_string().as_bytes(), "");
        let resp = route_with_web_host(
            &raw,
            &Snapshot { status: &status.into(), providers: &providers },
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200, "{}", parse_json_body(&resp));
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_ne!(calls[0].0, "codex");
    }

    #[test]
    fn corrupt_toggles_fail_closed_for_direct_pin_auto_and_compute_schedules() {
        let dir = crate::storage::tests::TempDir::new("sched-corrupt-toggles");
        fs::write(dir.path().join(crate::toggles::TOGGLES_FILE_NAME), "{corrupt").unwrap();
        let toggles = crate::toggles::ToggleStore::new(dir.path());
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let exec = Arc::new(StubPromptExecutor::new("unexpected"));
        let status_c = status.clone();
        let providers_c = providers.clone();
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_toggle_store(toggles)
            .with_schedule_test_memory()
            .with_now_fn(fixed_now)
            .with_cloud_fallback_snapshot(Arc::new(move || {
                Some((status_c.clone(), providers_c.clone()))
            }));

        // 1. Direct pin fails closed when toggles.json is corrupt.
        let mut pinned = schedule_run_for_fallback_test();
        pinned.execution_mode = ExecutionMode::Direct;
        pinned.provider = Some("codex".into());
        assert_eq!(
            dispatcher.dispatch(&pinned).unwrap_err(),
            "scheduled_thread_provider_unavailable"
        );

        // 2. Direct auto fails closed when toggles.json is corrupt.
        let mut auto_run = schedule_run_for_fallback_test();
        auto_run.execution_mode = ExecutionMode::Direct;
        auto_run.provider = None;
        assert_eq!(
            dispatcher.dispatch(&auto_run).unwrap_err(),
            NO_TOOL_CAPABLE_PROVIDER
        );

        // 3. Direct compute fails closed even on non-ML prompts when toggles.json is corrupt.
        let mut compute_run = schedule_run_for_fallback_test();
        compute_run.execution_mode = ExecutionMode::Direct;
        compute_run.compute = Some(ComputeContext {
            phase: Phase::Observe,
            ..Default::default()
        });
        assert_eq!(
            dispatcher.dispatch(&compute_run).unwrap_err(),
            NO_TOOL_CAPABLE_PROVIDER
        );
        assert!(exec.recorded.lock().unwrap().is_empty());

        // 4. Helper-level parity: non-orchestrator fails closed; orchestrator stays exempt.
        assert_eq!(
            schedule_runner::admission::admit_pin(
                &Snapshot { status: &status.clone().into(), providers: &providers },
                "codex",
                None,
                None,
                &AutoRoutePolicy::default(),
                None,
                true,
                ComputeContext::default(),
                false,
                None,
                fixed_now(),
            )
            .unwrap_err(),
            "scheduled_thread_provider_unavailable"
        );
        schedule_runner::admission::admit_pin(
            &Snapshot { status: &status.clone().into(), providers: &providers },
            "codex",
            None,
            None,
            &AutoRoutePolicy::default(),
            None,
            true,
            ComputeContext::default(),
            true,
            None,
            fixed_now(),
        )
        .expect("orchestrator remains exempt when toggles.json is corrupt");
        assert!(schedule_runner::admission::auto_cli(
            &status.clone().into(),
            &providers,
            None,
            true,
            None,
            false,
            fixed_now(),
            &AutoRoutePolicy::default(),
        ).is_none());
        assert!(schedule_runner::admission::auto_cli(
            &status.into(),
            &providers,
            None,
            true,
            None,
            true,
            fixed_now(),
            &AutoRoutePolicy::default(),
        ).is_some());
    }
}

#[test]
fn schedule_auto_stays_available_when_alternate_has_unused_canonical_quota() {
    use crate::schedules::ScheduleDispatcher;
    let now = fixed_now();
    let mut status = quota_status_with_meters(100.0, 10.0, 15.0, 20.0, 100.0, 30.0, json!({}));
    status["meters"]["codex"]["primary"] = json!({
        "pct": 100, "window_min": 30, "resets_at_epoch": now.timestamp() + 900
    });
    status["meters"]["antigravity"]["age_min"] = json!(240);
    let providers = json!({"antigravity":{"enabled":false}});
    let dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(LocalThenCloudExecutor {
        local: || Ok("unused".into()),
        recorded: Mutex::new(Vec::new()),
    }))
    .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
    let quota = dispatcher.quota_windows(now.timestamp_millis());
    assert!(quota.reset_by_provider_ms.contains_key("claude"));
    for provider in ["codex", "openai", "antigravity", "auto"] {
        assert!(!quota.reset_by_provider_ms.contains_key(provider), "{provider}");
    }
}

#[test]
fn scheduled_auto_fallback_only_reselects_on_pre_execution_failure() {
    for (error, retry) in [
        (PromptError::QuotaExhausted("quota_exhausted".into()), true),
        (PromptError::Backend("quota_exhausted".into()), true),
        (PromptError::Backend("cli_spawn_failed".into()), true),
        (PromptError::Unavailable("cli_spawn_failed: Other".into()), true),
        (PromptError::Unavailable("unknown".into()), false),
        (PromptError::Unavailable("loopback_unavailable".into()), false),
        (PromptError::Backend("upstream_connect_failed".into()), true),
        (PromptError::Backend("upstream_unavailable".into()), false),
        (PromptError::Backend("prompt_backend_error".into()), false),
        (PromptError::Backend("cli_wait_failed".into()), false),
        (cli_exit_failure("claude", Some(1), b"quota exceeded", b"work started"), false),
        (PromptError::QuotaExhausted("cli_failed malformed".into()), false),
        (PromptError::Timeout("timeout".into()), false),
    ] {
        let exec = Arc::new(SequencedFallbackExecutor {
            outcomes: Mutex::new(BTreeMap::from([
                ("claude".into(), Err(error.clone())),
                ("codex".into(), Ok("recovered".into())),
            ])),
            calls: Mutex::new(Vec::new()),
            supports_local: false,
            vision_providers: vec![],
        });
        let mut cfg = WebHostConfig::new().with_prompt_executor(exec.clone()).for_schedule();
        cfg.schedule_auto = true;
        let status = quota_status_with_meters(10., 10., 20., 20., 80., 80., json!({}));
        let providers = json!({"claude":{"enabled":true},"codex":{"enabled":true},
            "antigravity":{"enabled":false},"bonsai":{"enabled":false}});
        let snap = Snapshot { status: &status.into(), providers: &providers };
        let payload = br#"{"prompt":"Summarize changes","provider":"auto"}"#;
        let resp = route_with_web_host(&http_post("/v1/prompt", payload, ""), &snap, &cfg, None, fixed_now());
        let calls = exec.calls.lock().unwrap();
        let seen: Vec<_> = calls.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(seen, if retry { vec!["claude", "codex"] } else { vec!["claude"] }, "{error:?}");
        assert_eq!(resp.status == 200, retry);
    }
}
