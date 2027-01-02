mod schedule_compute_tests {
    use super::*;
    use crate::schedules::ScheduleDispatcher;
    use fw_core::policy_eval::compute::{ComputeContext, Phase};

    fn dispatcher(exec: Arc<dyn PromptExecutor>) -> PromptExecutorScheduleDispatcher {
        let mut d = PromptExecutorScheduleDispatcher::new(exec)
            .with_cloud_fallback_snapshot(cloud_snapshot_for_test())
            .with_now_fn(fixed_now);
        d.memory_fn = || crate::host::snapshot_from_bytes(100, 30);
        d
    }

    #[test]
    fn blind_review_requires_an_independent_astra_provider() {
        let exec = Arc::new(StubPromptExecutor::new("review"));
        let d = dispatcher(exec.clone());
        let mut run = schedule_run_for_fallback_test();
        run.compute = Some(serde_json::from_value(json!({"blind_review":true})).unwrap());
        assert_eq!(d.dispatch(&run).unwrap_err(), "missing_author_provider");
        run.compute.as_mut().unwrap().author_provider = Some(ProviderKind::Codex);
        assert_eq!(d.dispatch(&run).unwrap_err(), "astra_unavailable");
        assert!(exec.recorded.lock().unwrap().is_empty());
        run.compute = Some(
            serde_json::from_value(json!({
                "phase":"audit", "blind_review":true, "author_provider":"claude"
            }))
            .unwrap(),
        );
        assert_eq!(d.dispatch(&run).unwrap(), "[codex/gpt-6.3-astra] review");
        assert_eq!(exec.recorded.lock().unwrap().len(), 1);
    }

    #[test]
    fn observe_uses_real_slot_checks_then_colab_then_cloud() {
        let cli = Arc::new(MockCliPromptRunner::new("cloud"));
        let harness = (*delegate_executor(true, true))
            .clone()
            .with_cli_runner(cli.clone());
        let tracker = harness.local_concurrency.clone();
        let mut d = dispatcher(Arc::new(harness.clone()));
        d.executor = SchedulePromptExecutor::Harness(harness);
        let mut run = schedule_run_for_fallback_test();
        run.prompt = "Summarize the supplied text".into();
        run.compute = Some(ComputeContext {
            phase: Phase::Observe,
            ..Default::default()
        });
        assert!(d.dispatch(&run).unwrap().starts_with("[qwen4/"));
        let _busy = tracker
            .try_acquire(DEFAULT_QWEN4_ABLITERATED_BASE_URL)
            .unwrap();
        assert!(d.dispatch(&run).unwrap().starts_with("[colab/"));
        assert!(cli.recorded.lock().unwrap().is_empty());
        let _colab_busy = tracker.try_acquire_colab().unwrap();
        assert!(d.dispatch(&run).unwrap().ends_with("] cloud"));
        let calls = cli.recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].provider, "claude");
        assert_eq!(calls[0].effort.as_deref(), Some("medium"));
    }

    #[test]
    fn observe_skips_a_live_qwen_endpoint_omitted_from_the_provider_catalog() {
        let harness = (*delegate_executor(true, true)).clone();
        let mut d = dispatcher(Arc::new(harness.clone())).with_cloud_fallback_snapshot(Arc::new(|| {
            let (status, mut providers) = cloud_snapshot_for_test()()?;
            providers["qwen4"] = json!({"models":["different-local"]});
            Some((status, providers))
        }));
        d.executor = SchedulePromptExecutor::Harness(harness);
        let mut run = schedule_run_for_fallback_test();
        run.prompt = "Summarize the supplied text".into();
        run.compute = Some(ComputeContext { phase: Phase::Observe, ..Default::default() });
        assert!(d.dispatch(&run).unwrap().starts_with("[colab/"));
    }

    #[test]
    fn unknown_ram_skips_local_and_risk_classification_overrides_observe() {
        let cli = Arc::new(MockCliPromptRunner::new("answer"));
        let harness = (*delegate_executor(true, true))
            .clone()
            .with_cli_runner(cli);
        let mut d = dispatcher(Arc::new(harness.clone()));
        d.executor = SchedulePromptExecutor::Harness(harness);
        d.memory_fn = || None;
        let mut run = schedule_run_for_fallback_test();
        run.compute = Some(ComputeContext {
            phase: Phase::Observe,
            ..Default::default()
        });
        run.prompt = "Summarize the supplied text".into();
        assert!(d.dispatch(&run).unwrap().starts_with("[colab/"));
        run.prompt = "Review auth changes".into();
        assert_eq!(d.dispatch(&run).unwrap(), "[codex/gpt-6.3-astra] answer");
    }

    #[test]
    fn targeted_astra_bypasses_healthy_local_and_stops_after_one_stall() {
        let cli = Arc::new(MockCliPromptRunner::new("answer"));
        let harness = (*delegate_executor(true, true))
            .clone()
            .with_cli_runner(cli.clone());
        let mut d = dispatcher(Arc::new(harness.clone()));
        d.executor = SchedulePromptExecutor::Harness(harness);
        let mut run = schedule_run_for_fallback_test();
        run.model = Some("stale-model".into());
        for (context, effort) in [
            (json!({"phase":"build"}), "high"),
            (json!({"phase":"observe","stall_count":1}), "low"),
            (json!({"phase":"audit","merge_conflict":true}), "high"),
        ] {
            run.compute = Some(serde_json::from_value(context).unwrap());
            assert_eq!(d.dispatch(&run).unwrap(), "[codex/gpt-6.3-astra] answer");
            let call = cli.recorded.lock().unwrap().pop().unwrap();
            assert_eq!(call.effort.as_deref(), Some(effort));
        }
        run.compute.as_mut().unwrap().stall_count = 2;
        assert_eq!(d.dispatch(&run).unwrap_err(), "replan_required");
        assert!(cli.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn scheduled_astra_admits_only_the_requested_model_and_trigger_effort() {
        let astra = "gpt-6.3-astra";
        for (models, build, rescue) in [
            (json!(["gpt-6.2-sol"]), false, false),
            (json!([astra]), true, true),
            (json!([{"id":astra, "enabled":false}, "gpt-6.2-sol"]), false, false),
            (json!([{"id":astra, "supported_effort_levels":["high"]}]), true, false),
            (json!([{"id":astra, "supported_effort_levels":["low"]}]), false, true),
        ] {
            let exec = Arc::new(StubPromptExecutor::new("done"));
            let d = dispatcher(exec.clone()).with_cloud_fallback_snapshot(Arc::new(move || {
                let (status, mut providers) = cloud_snapshot_for_test()()?;
                providers["codex"]["models"] = models.clone();
                Some((status, providers))
            }));
            for (phase, stall_count, effort, allowed) in [
                (Phase::Build, 0, "high", build),
                (Phase::Observe, 1, "low", rescue),
            ] {
                let mut run = schedule_run_for_fallback_test();
                run.compute = Some(ComputeContext { phase, stall_count, ..Default::default() });
                let result = d.dispatch(&run);
                let mut calls = exec.recorded.lock().unwrap();
                if allowed {
                    assert_eq!(result.unwrap(), "[codex/gpt-6.3-astra] done");
                    assert_eq!(calls.pop().unwrap().effort.as_deref(), Some(effort));
                } else {
                    assert_eq!(result.unwrap_err(), "astra_unavailable");
                }
                assert!(calls.is_empty());
            }
        }
    }

    #[test]
    fn schedule_provider_only_pin_resolves_live_models_or_stops_before_launch() {
        for (models, accepted) in [
            (json!(["vendor/next@v2"]), true),
            (json!([{"id":"vendor/next@v2","enabled":false}]), false),
            (json!([{"id":"vendor/next@v2","supported_effort_levels":["low"]}]), false),
            (json!(["gemini-4-blocked","bad id"]), false),
        ] {
            let exec = Arc::new(StubPromptExecutor::new("done"));
            let d = dispatcher(exec.clone()).with_cloud_fallback_snapshot(Arc::new(move || {
                let (status, mut providers) = cloud_snapshot_for_test()()?;
                providers["codex"]["models"] = models.clone();
                Some((status, providers))
            }));
            let mut run = schedule_run_for_fallback_test();
            run.provider = Some("codex".into());
            run.reasoning_effort = Some("high".into());
            for model in [None, Some("AuTo".into())] {
                run.model = model;
                let result = d.dispatch(&run);
                let mut calls = exec.recorded.lock().unwrap();
                if accepted {
                    assert_eq!(result.unwrap(), "[codex/vendor/next@v2] done");
                    assert_eq!(calls.pop().unwrap().effort.as_deref(), Some("high"));
                } else {
                    assert_eq!(result.unwrap_err(), "scheduled_model_unavailable");
                }
                assert!(calls.is_empty());
            }
        }
    }

    #[test]
    fn schedule_explicit_agy_model_checks_raw_offer_without_changing_automatic_ownership() {
        let exec = Arc::new(StubPromptExecutor::new("done"));
        let d = dispatcher(exec.clone()).with_cloud_fallback_snapshot(Arc::new(|| {
            let (status, mut providers) = cloud_snapshot_for_test()()?;
            providers["antigravity"] = json!({"models":[
                "gemini-4-neon",
                {"id":"claude-opus-5-5","supported_effort_levels":["high"]},
                {"id":"claude-sonnet-5-6","enabled":false}
            ]});
            Some((status, providers))
        }));
        let mut run = schedule_run_for_fallback_test();
        run.provider = Some("agy".into());
        run.model = Some("claude-opus-5-5".into());
        run.reasoning_effort = Some("high".into());
        d.dispatch(&run).unwrap();
        run.reasoning_effort = Some("low".into());
        assert_eq!(d.dispatch(&run).unwrap_err(), "scheduled_model_unavailable");
        run.model = Some("claude-sonnet-5-6".into());
        assert_eq!(d.dispatch(&run).unwrap_err(), "scheduled_model_unavailable");
        run.model = None;
        d.dispatch(&run).unwrap();
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(calls[1].model.as_deref(), Some("gemini-4-neon"));
    }

    #[test]
    fn schedule_quota_fallback_uses_the_alternatives_admitted_effort() {
        let exec = Arc::new(StubPromptExecutor::new("done"));
        let d = dispatcher(exec.clone()).with_cloud_fallback_snapshot(Arc::new(|| {
            let (mut status, mut providers) = cloud_snapshot_for_test()()?;
            status["meters"]["claude"]["weekly"]["pct"] = json!(100);
            providers["codex"]["models"] = json!([
                {"id":"gpt-6.2-sol","supported_effort_levels":["medium"]}
            ]);
            providers["antigravity"] = json!({"enabled":false});
            Some((status, providers))
        }));
        let mut run = schedule_run_for_fallback_test();
        run.provider = Some("claude".into());
        run.model = Some("claude-opus-5-5".into());
        run.reasoning_effort = Some("high".into());
        d.dispatch(&run).unwrap();
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(calls[0].effort.as_deref(), Some("medium"));
    }

    #[test]
    fn scheduled_pin_checks_luna_and_its_effort_without_a_standard_probe() {
        let exec = Arc::new(StubPromptExecutor::new("done"));
        let d = dispatcher(exec.clone()).with_cloud_fallback_snapshot(Arc::new(|| {
            let (status, mut providers) = cloud_snapshot_for_test()()?;
            providers["codex"]["models"] = json!([
                {"id":"gpt-6-luna", "supported_effort_levels":["low"]}
            ]);
            Some((status, providers))
        }));
        let mut run = schedule_run_for_fallback_test();
        run.provider = Some("codex".into());
        run.model = Some("gpt-6-luna".into());
        run.reasoning_effort = Some("low".into());
        assert_eq!(d.dispatch(&run).unwrap(), "[codex/gpt-6-luna] done");
        run.reasoning_effort = Some("high".into());
        assert_eq!(d.dispatch(&run).unwrap_err(), "scheduled_model_unavailable");
        run.model = Some("gpt-6.2-sol".into());
        assert_eq!(d.dispatch(&run).unwrap_err(), "scheduled_model_unavailable");
        assert_eq!(exec.recorded.lock().unwrap().len(), 1);
    }

    #[test]
    fn astra_cannot_use_unknown_exhausted_disabled_or_held_codex() {
        for case in ["unknown", "capped", "disabled", "held", "stale"] {
            let exec = Arc::new(StubPromptExecutor::new("unexpected"));
            let (mut status, mut providers) = cloud_snapshot_for_test()().unwrap();
            match case {
                "unknown" => status["meters"]["codex"]["weekly"] = Value::Null,
                "capped" => status["meters"]["codex"]["weekly"]["pct"] = json!(100),
                "disabled" => providers["codex"]["enabled"] = json!(false),
                "held" => status["provider_pacing_modes"]["codex"] = json!("hold"),
                _ => status["meters"]["codex"]["stale"] = json!(true),
            }
            let d = dispatcher(exec.clone()).with_cloud_fallback_snapshot(Arc::new(move || {
                Some((status.clone(), providers.clone()))
            }));
            let mut run = schedule_run_for_fallback_test();
            run.compute = Some(ComputeContext {
                phase: Phase::Build,
                ..Default::default()
            });
            assert_eq!(d.dispatch(&run).unwrap_err(), "astra_unavailable", "{case}");
            assert!(exec.recorded.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn schedule_auto_switches_after_auth_but_never_replays_a_timeout() {
        struct FailedFirst(Mutex<Vec<String>>, bool);
        impl PromptExecutor for FailedFirst {
            fn execute(&self, req: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                let mut calls = self.0.lock().unwrap();
                calls.push(req.provider.clone());
                if self.1 {
                    return Err(PromptError::Timeout("ambiguous".into()));
                }
                if calls.len() == 1 {
                    return Err(cli_exit_failure("claude", Some(1), b"not logged in", b""));
                }
                StubPromptExecutor::new("recovered").execute(req)
            }
        }
        for compute in [None, Some(ComputeContext::default())] {
            for timeout in [false, true] {
                let exec = Arc::new(FailedFirst(Mutex::new(Vec::new()), timeout));
                let mut run = schedule_run_for_fallback_test();
                run.compute = compute;
                assert_eq!(dispatcher(exec.clone()).dispatch(&run).is_err(), timeout);
                let calls = exec.0.lock().unwrap();
                assert_eq!(calls.len(), if timeout { 1 } else { 2 });
                if !timeout {
                    assert_ne!(calls[0], calls[1]);
                }
            }
        }
    }

    #[test]
    fn schedule_auto_never_replays_ambiguous_cli_failures() {
        struct Failed(Mutex<usize>, PromptError);
        impl PromptExecutor for Failed {
            fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
                *self.0.lock().unwrap() += 1;
                Err(self.1.clone())
            }
        }
        for compute in [None, Some(ComputeContext::default())] {
            let mut run = schedule_run_for_fallback_test();
            run.compute = compute;
            for err in [
                cli_exit_failure("codex", Some(1), b"", b"the tool says unauthorized"),
                cli_exit_failure("gemini", Some(2), b"not logged in", b"tool_call: saved"),
                cli_exit_failure("codex", Some(1), b"broken pipe", b""),
                cli_exit_failure("codex", Some(1), b"quota exceeded", b""),
                PromptError::Backend(CLI_EMPTY_OUTPUT.into()),
                PromptError::Backend("cli_stdout_read_failed".into()),
                PromptError::Backend("cli_wait_failed".into()),
            ] {
                let exec = Arc::new(Failed(Mutex::new(0), err));
                assert!(dispatcher(exec.clone()).dispatch(&run).is_err());
                assert_eq!(*exec.0.lock().unwrap(), 1);
            }
            let exec = Arc::new(Failed(Mutex::new(0), PromptError::Unavailable("cli_not_found".into())));
            assert_eq!(dispatcher(exec.clone()).dispatch(&run).unwrap_err(), NO_TOOL_CAPABLE_PROVIDER);
            assert!(*exec.0.lock().unwrap() > 1);
        }
    }

    #[test]
    fn schedule_default_is_a_preference_but_explicit_provider_is_a_pin() {
        use crate::toggles::{TogglePatch, ToggleStore};
        let store = ToggleStore::new(crate::storage::tests::temp_root("schedule-default"));
        store.apply_patch(&TogglePatch {
            default_schedule_provider: Some("claude".into()),
            ..Default::default()
        }, 1).unwrap();
        for disabled in [true, false] {
            let exec = Arc::new(ModelRecordingExecutor {
                calls: Mutex::new(vec![]), missing: vec!["claude"],
            });
            let d = dispatcher(exec.clone()).with_toggle_store(store.clone())
                .with_cloud_fallback_snapshot(Arc::new(move || {
                    let (status, mut providers) = cloud_snapshot_for_test()()?;
                    providers["claude"]["enabled"] = json!(!disabled);
                    Some((status, providers))
                }));
            let mut run = schedule_run_for_fallback_test();
            d.dispatch(&run).unwrap();
            assert_ne!(exec.calls.lock().unwrap().last().unwrap().0, "claude");
            exec.calls.lock().unwrap().clear();
            run.provider = Some("claude".into());
            assert!(d.dispatch(&run).is_err());
            assert!(exec.calls.lock().unwrap().iter().all(|(name, _)| name == "claude"));
        }
    }

    #[test]
    fn missing_fast_cli_reselects_and_explicit_pins_stay_pinned() {
        let exec = Arc::new(ModelRecordingExecutor {
            calls: Mutex::new(vec![]),
            missing: vec!["claude"],
        });
        let d = dispatcher(exec.clone());
        let mut run = schedule_run_for_fallback_test();
        run.compute = Some(ComputeContext::default());
        d.dispatch(&run).unwrap();
        run.provider = Some("codex".into());
        run.model = Some("pinned".into());
        run.compute.as_mut().unwrap().phase = Phase::Build;
        d.dispatch(&run).unwrap();
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, "claude");
        assert_ne!(calls[1].0, "claude");
        assert_ne!(calls[1].1.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(calls[2], ("codex".into(), Some("pinned".into())));
    }

    #[test]
    fn pinned_schedule_normalizes_and_preserves_explicit_reasoning_effort() {
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let d = dispatcher(exec.clone());
        let mut run = schedule_run_for_fallback_test();
        run.provider = Some("codex".into());
        run.compute = None;
        run.reasoning_effort = Some("  HIGH  ".into());
        d.dispatch(&run).unwrap();
        run.reasoning_effort = Some("   ".into());
        d.dispatch(&run).unwrap();
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].provider, "codex");
        assert_eq!(calls[0].effort.as_deref(), Some("high"));
        assert_eq!(calls[1].effort, None);
    }

    #[test]
    fn schedule_compute_preserves_from_stores_ml_isolation_when_toggles_unset() {
        use crate::toggles::TOGGLES_FILE_NAME;

        let root = crate::storage::tests::TempDir::new("schedule-compute-ml-toggle");
        let toggles = ToggleStore::new(root.path());
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": false}
                }))
                .unwrap(),
                1,
            )
            .unwrap();
        let store = ThreadStore::open(root.path()).unwrap();
        let svc = Arc::new(crate::runner::SessionService::new(
            store,
            Arc::new(crate::runner::StubAgentRunner::new()),
        ));
        let claude_only_snapshot = Arc::new(|| {
            let (status, mut providers) = cloud_snapshot_for_test()()?;
            providers["claude"]["enabled"] = json!(true);
            providers["codex"]["enabled"] = json!(false);
            providers["antigravity"]["enabled"] = json!(false);
            providers["bonsai"]["enabled"] = json!(false);
            Some((status, providers))
        });
        let exec = Arc::new(StubPromptExecutor::new("ok"));
        let token = crate::http::BearerToken::new("schedule-compute-test-bearer-token-32").unwrap();
        let d = dispatcher(exec.clone()).with_cloud_fallback_snapshot(claude_only_snapshot.clone());
        assert!(d.toggles.is_none());
        crate::http::LoopbackServer::bind(0, Some(token.clone()))
            .unwrap()
            .with_auto_policy(AutoPolicyStore::new(root.path()))
            .attach_schedule_routes(&d.routes, svc.clone(), None);

        let mut run = schedule_run_for_fallback_test();
        run.prompt = "Review Qwen embeddings".into();
        run.compute = Some(ComputeContext {
            phase: Phase::Observe,
            ..Default::default()
        });

        // 1. self.toggles is None: must preserve claude_ml_context_isolation=false loaded by from_stores.
        assert!(d.dispatch(&run).unwrap().starts_with("[claude/"));
        assert_eq!(exec.recorded.lock().unwrap().pop().unwrap().provider, "claude");

        // 2. self.toggles is Some(corrupt): must override from_stores and fail closed.
        let corrupt_root = crate::storage::tests::TempDir::new("schedule-compute-ml-corrupt");
        fs::write(corrupt_root.path().join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        let d_corrupt = dispatcher(exec.clone())
            .with_cloud_fallback_snapshot(claude_only_snapshot)
            .with_toggle_store(ToggleStore::new(corrupt_root.path()));
        crate::http::LoopbackServer::bind(0, Some(token))
            .unwrap()
            .with_auto_policy(AutoPolicyStore::new(root.path()))
            .attach_schedule_routes(&d_corrupt.routes, svc, None);
        assert_eq!(d_corrupt.dispatch(&run).unwrap_err(), NO_TOOL_CAPABLE_PROVIDER);
        assert!(exec.recorded.lock().unwrap().is_empty());

        // 3. Re-enabling isolation in from_stores dir with self.toggles=None limits Claude to the approved generation.
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": true}
                }))
                .unwrap(),
                2,
            )
            .unwrap();
        assert_eq!(d.dispatch(&run).unwrap(), "[claude/claude-opus-5-6] ok");
    }

    /// Meters at the given Claude, Codex and Antigravity use, and a toggle store with the
    /// ladder on for `enabled`.
    fn ladder_dispatcher(
        exec: Arc<dyn PromptExecutor>,
        dir: &std::path::Path,
        usage: Arc<Mutex<[f64; 3]>>,
        enabled: &[&str],
    ) -> PromptExecutorScheduleDispatcher {
        let store = ToggleStore::new(dir);
        for name in enabled {
            let patch = json!({"providers": {*name: {"step_down_enabled": true}}});
            store.apply_patch(&serde_json::from_value(patch).unwrap(), 1).unwrap();
        }
        dispatcher(exec).with_toggle_store(store).with_cloud_fallback_snapshot(Arc::new(move || {
            let [claude, codex, agy] = *usage.lock().unwrap();
            let status =
                quota_status_with_meters(claude, claude, codex, codex, agy, agy, json!({}));
            Some((status, json!({
                "claude": {"enabled": claude < 100.0},
                "codex": {"enabled": codex < 100.0},
                "antigravity": {"enabled": agy < 100.0},
            })))
        }))
    }

    /// Provider, model and effort of the only launch since the last call.
    fn launched(exec: &StubPromptExecutor) -> [String; 3] {
        let mut calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let call = calls.pop().unwrap();
        [call.provider, call.model.unwrap(), call.effort.unwrap()]
    }

    #[test]
    fn schedule_admission_auto_follows_the_step_down_ladder() {
        let state = |on: bool| {
            let mut toggles = ToggleState::default();
            toggles.providers.entry("claude".into()).or_default().step_down_enabled = on;
            toggles
        };
        let all = json!({"claude":{"enabled":true},"codex":{"enabled":true},"antigravity":{"enabled":false}});
        let only_claude = json!({"claude":{"enabled":true},"codex":{"enabled":false},"antigravity":{"enabled":false}});
        let auto = |pct: f64, providers: &Value, toggles: Option<&ToggleState>, orchestrator| {
            let status = quota_status_with_meters(pct, pct, 84.0, 84.0, 20.0, 20.0, json!({}));
            schedule_runner::admission::auto_cli(
                &status.into(), providers, toggles, false, None, orchestrator, fixed_now(),
                &AutoRoutePolicy::default(),
            )
            .map(|route| (route.provider, route.model))
        };
        let (on, off) = (state(true), state(false));
        let sonnet = Some((ProviderKind::Claude, "claude-sonnet-5-6".to_owned()));
        let haiku = Some((ProviderKind::Claude, "claude-haiku-5-5".to_owned()));
        for pct in [50.0, 79.0, 83.0] {
            assert_eq!(auto(pct, &only_claude, Some(&off), false), sonnet, "{pct}");
            assert_eq!(auto(pct, &only_claude, None, false), sonnet, "{pct}");
        }
        // Another family with room takes over before the model changes.
        assert_eq!(auto(79.0, &all, Some(&off), false), sonnet);
        assert_eq!(auto(79.0, &all, Some(&on), false).unwrap().0, ProviderKind::Codex);
        // Alone, Claude changes model, then holds until it is clear of the cap.
        assert_eq!(auto(83.0, &only_claude, Some(&on), false), haiku);
        assert_eq!(auto(86.0, &only_claude, Some(&on), false), None);
        assert_eq!(auto(83.0, &only_claude, Some(&on), false), None);
        assert_eq!(auto(83.0, &only_claude, Some(&on), true), sonnet, "orchestrators are exempt");
        assert_eq!(auto(82.0, &only_claude, Some(&on), false), haiku);
    }

    #[test]
    fn schedule_admission_records_the_step_down_reason() {
        let mut toggles = ToggleState::default();
        toggles.providers.entry("claude".into()).or_default().step_down_enabled = true;
        let providers = json!({"claude":{"enabled":true},"codex":{"enabled":false},"antigravity":{"enabled":false}});
        let decide = |pct: f64, toggles: Option<&ToggleState>| {
            let status = quota_status_with_meters(pct, pct, 20.0, 20.0, 20.0, 20.0, json!({}));
            let mut decision = evaluate_for_tier(
                &schedule_runner::admission::request(Default::default(), ProviderKind::Codex),
                &status, &providers, None, fixed_now(), Default::default(), |_| true,
            );
            let before = decision.clone();
            schedule_runner::admission::step_down_auto(
                &mut decision, &Snapshot { status: &status.into(), providers: &providers }, toggles,
                &AutoRoutePolicy::default(), false, fixed_now(),
            );
            (decision != before, decision.allowed, decision.reason)
        };
        assert_eq!(decide(83.0, Some(&toggles)), (true, true, "step_down_model_downgrade".into()));
        decide(86.0, Some(&toggles));
        assert_eq!(decide(83.0, Some(&toggles)), (true, false, "step_down_hold".into()));
        assert!(!decide(83.0, None).0);
        assert!(!decide(83.0, Some(&ToggleState::default())).0);
    }

    #[test]
    fn schedule_admission_pin_steps_down_only_what_the_schedule_left_open() {
        let mut toggles = ToggleState::default();
        toggles.providers.entry("claude".into()).or_default().step_down_enabled = true;
        let off = ToggleState::default();
        let providers = json!({"claude":{"enabled":true}});
        let admit = |pct: f64, model, context, toggles: &ToggleState, orchestrator| {
            let status = quota_status_with_meters(pct, pct, 20.0, 20.0, 20.0, 20.0, json!({}));
            schedule_runner::admission::admit_pin(
                &Snapshot { status: &status.into(), providers: &providers },
                "claude", model, None, &AutoRoutePolicy::default(), Some(toggles), false,
                context, orchestrator, None, fixed_now(),
            )
        };
        let haiku = Some("claude-haiku-5-5".to_owned());
        let open = ComputeContext::default();
        // No model list is configured, so `None` leaves the choice to the CLI.
        assert_eq!(admit(83.0, None, open, &off, false).unwrap(), None);
        assert_eq!(admit(79.0, None, open, &toggles, false).unwrap(), None);
        assert_eq!(admit(83.0, None, open, &toggles, false).unwrap(), haiku);
        assert_eq!(admit(83.0, None, open, &toggles, true).unwrap(), None);
        let high_risk = ComputeContext { high_risk: true, ..open };
        assert_eq!(admit(83.0, None, high_risk, &toggles, false).unwrap(), None);
        let opus = Some("claude-opus-5-6");
        assert_eq!(admit(83.0, opus, open, &toggles, false).unwrap().as_deref(), opus);
        // The hold covers a pinned model too, down to the release point.
        assert_eq!(admit(86.0, opus, open, &toggles, false).unwrap_err(), "hard_cap");
        assert_eq!(admit(83.0, opus, open, &toggles, false).unwrap_err(), "hard_cap");
        assert_eq!(admit(82.0, opus, open, &toggles, false).unwrap().as_deref(), opus);
        assert_eq!(admit(86.0, opus, open, &off, false).unwrap_err(), "hard_cap");
        assert_eq!(admit(83.0, opus, open, &off, false).unwrap().as_deref(), opus);
    }

    #[test]
    fn schedule_compute_escalation_stays_under_the_step_down_ceiling() {
        let dir = crate::storage::tests::TempDir::new("schedule-compute-ladder");
        let exec = Arc::new(StubPromptExecutor::new("done"));
        let usage = Arc::new(Mutex::new([20.0, 50.0, 20.0]));
        let d = ladder_dispatcher(exec.clone(), dir.path(), usage.clone(), &["codex"]);
        let at = |pct: f64, context: Value| {
            usage.lock().unwrap()[1] = pct;
            let mut run = schedule_run_for_fallback_test();
            // The default prompt reads as a review, which keeps its effort and model.
            run.prompt = "Rename a field".into();
            run.compute = Some(serde_json::from_value(context).unwrap());
            d.dispatch(&run).map(|_| {
                let [provider, model, effort] = launched(&exec);
                assert_eq!((provider.as_str(), model.as_str()), ("codex", "gpt-6.3-astra"));
                effort
            })
        };
        let build = || json!({"phase":"build"});
        assert_eq!(at(50.0, build()).unwrap(), "high");
        assert_eq!(at(71.0, build()).unwrap(), "medium");
        // Inside the release margin the ceiling stays, run after run.
        for pct in [69.0, 68.0, 69.5] {
            assert_eq!(at(pct, build()).unwrap(), "medium", "{pct}");
        }
        assert_eq!(at(67.0, build()).unwrap(), "high");
        // The rescue run already uses the lowest effort. High-risk work keeps its effort.
        assert_eq!(at(83.0, json!({"phase":"observe","stall_count":1})).unwrap(), "low");
        assert_eq!(at(83.0, json!({"phase":"build","high_risk":true})).unwrap(), "high");
        // A held provider is not reopened by a trigger, and nothing else stands in for Astra.
        assert_eq!(at(86.0, build()).unwrap_err(), "astra_unavailable");
        assert_eq!(at(83.0, build()).unwrap_err(), "astra_unavailable");
        assert_eq!(at(82.0, build()).unwrap(), "medium");
    }

    #[test]
    fn schedule_compute_escalation_needs_the_effort_the_step_down_ceiling_allows() {
        use crate::dispatch_eval::effort_matrix::{fixture_catalog, with_catalog};
        let mut catalog = fixture_catalog(ProviderKind::Codex).unwrap();
        catalog.models.retain(|m| m.id == "gpt-6.3-astra");
        assert_eq!(catalog.models.len(), 1);
        catalog.models[0].supported_effort_levels = vec!["high".into()];
        let dir = crate::storage::tests::TempDir::new("schedule-compute-high-only");
        let exec = Arc::new(StubPromptExecutor::new("done"));
        let usage = Arc::new(Mutex::new([20.0, 50.0, 20.0]));
        let d = ladder_dispatcher(exec.clone(), dir.path(), usage.clone(), &["codex"]);
        let at = |pct: f64, high_risk| {
            usage.lock().unwrap()[1] = pct;
            let mut run = schedule_run_for_fallback_test();
            run.prompt = "Rename a field".into();
            run.compute = Some(ComputeContext { phase: Phase::Build, high_risk, ..Default::default() });
            d.dispatch(&run).map(|_| launched(&exec)[2].clone())
        };
        with_catalog(ProviderKind::Codex, catalog, || {
            assert_eq!(at(50.0, false).unwrap(), "high");
            assert_eq!(at(71.0, false).unwrap_err(), "astra_unavailable");
            assert_eq!(at(69.0, false).unwrap_err(), "astra_unavailable");
            // High-risk work never needed the lower effort.
            assert_eq!(at(71.0, true).unwrap(), "high");
            assert_eq!(at(67.0, false).unwrap(), "high");
        });
    }

    #[test]
    fn schedule_compute_step_down_skips_a_model_below_the_capability_floor() {
        let mut toggles = ToggleState::default();
        toggles.providers.entry("claude".into()).or_default().step_down_enabled = true;
        let providers = json!({"claude":{"enabled":true},"codex":{"enabled":true},"antigravity":{"enabled":false}});
        let status = quota_status_with_meters(83.0, 83.0, 20.0, 20.0, 20.0, 20.0, json!({}));
        let snap = Snapshot { status: &status.clone().into(), providers: &providers };
        let haiku = "claude-haiku-5-5";
        // Every Claude model the step-down leaves in an Auto decision, and the admitted pin.
        let claude_models = |score: f64| {
            let mut policy = AutoRoutePolicy::default();
            policy.capability_scores.insert(("claude".into(), haiku.into()), score);
            let mut auto = evaluate_for_tier(
                &schedule_runner::admission::request(Default::default(), ProviderKind::Codex),
                &status, &providers, None, fixed_now(),
                TierSelection { policy: Some(&policy), ..Default::default() }, |_| true,
            );
            schedule_runner::admission::step_down_auto(
                &mut auto, &snap, Some(&toggles), &policy, false, fixed_now(),
            );
            let models: Vec<_> = auto.provider.zip(auto.model).into_iter()
                .chain(auto.eligible_fallbacks.into_iter().map(|r| (r.provider, r.model)))
                .filter(|(provider, _)| *provider == ProviderKind::Claude)
                .map(|(_, model)| model)
                .collect();
            let pin = schedule_runner::admission::admit_pin(
                &snap, "claude", None, None, &policy, Some(&toggles), false,
                ComputeContext::default(), false, None, fixed_now(),
            );
            (models, pin.unwrap())
        };
        assert_eq!(claude_models(0.9), (vec![haiku.to_owned()], Some(haiku.to_owned())));
        let (models, pin) = claude_models(0.1);
        assert!(!models.is_empty() && !models.iter().any(|m| m == haiku), "{models:?}");
        assert_eq!(pin, None);
    }

    #[test]
    fn schedule_compute_ignores_the_step_down_ladder_when_it_is_off() {
        let dir = crate::storage::tests::TempDir::new("schedule-compute-ladder-off");
        let exec = Arc::new(StubPromptExecutor::new("done"));
        let usage = Arc::new(Mutex::new([84.0, 84.0, 100.0]));
        let d = ladder_dispatcher(exec.clone(), dir.path(), usage, &[]);
        let mut run = schedule_run_for_fallback_test();
        run.compute = Some(ComputeContext { phase: Phase::Build, ..Default::default() });
        d.dispatch(&run).unwrap();
        assert_eq!(launched(&exec), ["codex", "gpt-6.3-astra", "high"]);
    }

    #[test]
    fn schedule_compute_fast_cloud_follows_the_step_down_ladder() {
        let dir = crate::storage::tests::TempDir::new("schedule-compute-ladder-fast");
        let exec = Arc::new(StubPromptExecutor::new("done"));
        // A use of 100 also disables the provider, so only Claude can serve.
        let usage = Arc::new(Mutex::new([20.0, 100.0, 100.0]));
        let d = ladder_dispatcher(exec.clone(), dir.path(), usage.clone(), &["claude"]);
        let at = |pct: f64| {
            usage.lock().unwrap()[0] = pct;
            let mut run = schedule_run_for_fallback_test();
            run.prompt = "Rename a field".into();
            run.compute = Some(ComputeContext { phase: Phase::Triage, ..Default::default() });
            d.dispatch(&run).map(|_| launched(&exec)[1].clone())
        };
        assert_eq!(at(20.0).unwrap(), "claude-sonnet-5-6");
        assert_eq!(at(83.0).unwrap(), "claude-haiku-5-5");
        assert_eq!(at(80.0).unwrap(), "claude-haiku-5-5");
        assert_eq!(at(86.0).unwrap_err(), NO_TOOL_CAPABLE_PROVIDER);
        assert_eq!(at(83.0).unwrap_err(), NO_TOOL_CAPABLE_PROVIDER);
        assert_eq!(at(50.0).unwrap(), "claude-sonnet-5-6");
    }
}

/// A healthy probe with a separately observable transport for scheduled route tests.
pub(crate) fn schedule_test_harness(
    response: Result<u16, &str>,
    snapshot: Arc<ScheduleCloudSnapshot>,
) -> (PromptExecutorScheduleDispatcher, impl Fn() -> Vec<String>) {
    let transport = MockHarnessTransport::ok("local", DEFAULT_QWEN4_LOCAL_MODEL);
    match response {
        Ok(status) => transport.reply.lock().unwrap().as_mut().unwrap().status = status,
        Err(message) => {
            *transport.reply.lock().unwrap() = Err(NativeHarnessError::TransportIo(message.into()));
        }
    }
    let harness = (*delegate_executor(true, false))
        .clone()
        .with_loopback_runner(Arc::new(NativeHarnessRunner::new(
            transport.clone(),
            Arc::new(crate::native_harness::MapSecretProvider::new()),
        )));
    let mut d = PromptExecutorScheduleDispatcher::new(Arc::new(harness.clone()))
        .with_cloud_fallback_snapshot(snapshot);
    d.memory_fn = || crate::host::snapshot_from_bytes(100, 30);
    d.executor = SchedulePromptExecutor::Harness(harness);
    (d, move || transport.captured_bodies.lock().unwrap().clone())
}
