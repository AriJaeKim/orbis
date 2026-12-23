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
            assert_ne!(call.provider, "claude");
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
                    &Snapshot { status: &status, providers: &providers }, name, Some(model),
                    &policy, ComputeContext::default(), false, None, fixed_now());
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
            "hold", "reserve", "cap", "stale", "unknown", "disabled", "auth", "missing", "critical",
        ] {
            let exec = Arc::new(StubPromptExecutor::new("ok"));
            let (mut status, mut providers) = cloud_snapshot_for_test()().unwrap();
            // Disable other providers so quota-exhausted pins cannot fall back to another provider.
            providers["claude"]["enabled"] = json!(false);
            providers["antigravity"] = json!({ "enabled": false });
            match case {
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
            // The orchestrator exemption skips pacing holds only.
            let allowed = case == "hold";
            let pin = schedule_runner::admission::admit_pin(
                &Snapshot { status: &status, providers: &providers },
                "codex",
                None,
                &AutoRoutePolicy::default(),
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
    fn blind_pin_uses_the_selected_reviewer_family() {
        let (status, providers) = cloud_snapshot_for_test()().unwrap();
        let admit = |author| schedule_runner::admission::admit_pin(
            &Snapshot { status: &status, providers: &providers },
            "claude", None, &AutoRoutePolicy::default(),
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
        let response = route_with_web_host(&raw, &Snapshot { status:&status, providers:&providers },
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
        let t2 = svc1.tick(5_000);
        assert_eq!(t2.succeeded, 0);
        assert_eq!(t2.failed, 0);
        // After 15s backoff, retries and succeeds.
        let t3 = svc1.tick(17_000);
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
        svc2.request_run(&sched2.id, 1_000).unwrap();
        assert_eq!(svc2.tick(1_000).deferred_busy, 1);
        let expired_ms = 1_000 + (SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as i64) + 1_000;
        let t_fail = svc2.tick(expired_ms);
        assert_eq!(t_fail.failed, 1);
        assert_eq!(
            svc2.store().get(&sched2.id).unwrap().unwrap().run_history[0].status,
            OccurrenceStatus::Failed
        );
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
        let snap = Snapshot { status: &status, providers: &providers };
        let payload = br#"{"prompt":"Summarize changes","provider":"auto"}"#;
        let resp = route_with_web_host(&http_post("/v1/prompt", payload, ""), &snap, &cfg, None, fixed_now());
        let calls = exec.calls.lock().unwrap();
        let seen: Vec<_> = calls.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(seen, if retry { vec!["claude", "codex"] } else { vec!["claude"] }, "{error:?}");
        assert_eq!(resp.status == 200, retry);
    }
}
