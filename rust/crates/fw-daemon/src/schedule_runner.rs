use super::*;

#[path = "schedule_admission.rs"]
pub(crate) mod admission;
#[path = "schedule_compute.rs"]
mod compute;
#[path = "bounded_text/mod.rs"]
pub(crate) mod bounded_text;
#[path = "schedule_tool_evidence.rs"]
pub(in crate::web_host_routes) mod tool_evidence;
use tool_evidence::ToolEvidence;

impl crate::schedules::ScheduleDispatcher for PromptExecutorScheduleDispatcher {
    fn durable_claim(&self) -> bool {
        true
    }

    fn quota_windows(&self, now_ms: i64) -> crate::schedules::ScheduleQuotaWindows {
        let mut windows = crate::schedules::ScheduleQuotaWindows::default();
        let Some(now) = DateTime::from_timestamp_millis(now_ms) else {
            return windows;
        };
        let Some((status, providers)) =
            self.cloud_snapshot.as_ref().and_then(|snapshot| snapshot())
        else {
            return windows;
        };
        let mut auto_resets = Vec::new();
        for provider in SCHEDULE_TOOL_CAPABLE_PROVIDERS {
            let reset_ms =
                crate::dispatch_eval::schedule_quota_reset_ms(&status, provider.as_str(), now);
            if let Some(reset_ms) = reset_ms {
                windows.reset_by_provider_ms.extend(
                    provider_aliases(provider)
                        .iter()
                        .map(|alias| ((*alias).to_owned(), reset_ms)),
                );
            }
            if !crate::dispatch_eval::provider_is_disabled(&providers, provider) {
                auto_resets.push(reset_ms);
            }
        }
        // Auto may route to another provider. Wait only when every enabled
        // candidate has a known reset, and retry at the earliest of those.
        if let Some(resets) = auto_resets.into_iter().collect::<Option<Vec<_>>>()
            && let Some(first_reset) = resets.into_iter().min()
        {
            windows
                .reset_by_provider_ms
                .insert("auto".to_owned(), first_reset);
        }
        windows
    }

    fn dispatch(&self, run: &crate::schedules::DueScheduleRun) -> Result<String, String> {
        self.dispatch_observed(run).result
    }

    fn dispatch_observed(
        &self,
        run: &crate::schedules::DueScheduleRun,
    ) -> crate::schedules::ObservedDispatch {
        let evidence = ToolEvidence::default();
        let result = self.run_schedule(run, &evidence);
        let root = crate::execution_journal::schedule_root(&run.occurrence_id);
        crate::schedules::ObservedDispatch {
            tool_calls_attempted: evidence.tool_calls(&root, result.is_err()),
            submission: evidence.submission(&root),
            result,
        }
    }
}

impl PromptExecutorScheduleDispatcher {
    fn run_schedule(
        &self,
        run: &crate::schedules::DueScheduleRun,
        evidence: &ToolEvidence,
    ) -> Result<String, String> {
        // Resolve device-only work before defaults, compute, Auto or console routing.
        if let Some(result) = bounded_text::dispatch(self, run) {
            evidence.opaque();
            return result;
        }
        let calibration = run.category == crate::schedules::ScheduleCategory::ModelCalibration;
        if calibration {
            crate::calibration::check_memory((self.memory_fn)())?;
        }
        let explicit_provider = run
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .filter(|s| s != "auto");
        let explicit_model = run
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let explicit_effort = run
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let requested_auto = explicit_provider.is_none();
        let compute = run
            .compute
            .filter(|_| requested_auto && !calibration && run.core_id.is_none());
        let toggles = self.toggles.as_ref().map(ToggleStore::load).transpose();
        let toggle_unavailable = toggles.is_err();
        let toggle_state = toggles.ok().flatten();
        // Calibration and classified auto ticks choose their own model and provider.
        let toggle_defaults =
            if !calibration && compute.is_none() && (requested_auto || explicit_model.is_none()) {
                toggle_state.as_ref()
            } else {
                None
            };
        let provider = explicit_provider
            .or_else(|| {
                toggle_defaults
                    .and_then(|t| t.default_schedule_provider.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase)
                    .filter(|p| {
                        run.execution_mode != crate::schedules::ExecutionMode::Delegate
                            || !matches!(p.as_str(), "bonsai" | "ollama" | "freehand")
                    })
            })
            .unwrap_or_else(|| "auto".to_owned());
        let model = if run.execution_mode == crate::schedules::ExecutionMode::Delegate {
            if provider == "auto" {
                None
            } else {
                explicit_model.filter(|m| !m.eq_ignore_ascii_case("auto"))
            }
        } else {
            explicit_model.or_else(|| {
                toggle_defaults
                    .and_then(|t| t.default_schedule_model.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
        };
        let mut req = ResolvedPromptRequest {
            prompt: if calibration {
                format!("{}\n{}", run.prompt, crate::calibration::OUTPUT_CONTRACT)
            } else {
                run.prompt.clone()
            },
            provider,
            model,
            effort: explicit_effort,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: Some(crate::execution_journal::schedule_root(&run.occurrence_id)),
            permission_mode: None,
            // Only Direct runs execute this request's mode. Console runs resolve theirs
            // from the target thread. The CLI runner applies managed policy at launch.
            agy_mode: HeadlessMode::resolve(None, calibration || run.routing.read_only, None)
                .limit(crate::http::schedule_dispatch::target_thread_limit(
                    &self.routes,
                    run.target_thread_id.as_deref(),
                )),
        };
        let is_auto = req.provider == "auto";
        // A schedule pinned to an ML-capable provider (e.g. `codex` or `agy`) without
        // an explicit ML model must promote to that provider's ML model (`gpt-6.3-astra`
        // / `gemini-4-neon`) rather than failing with `ml_provider_excluded` when ML
        // context isolation is enabled.
        let ml_isolation = toggle_state
            .as_ref()
            .is_none_or(|t| t.safety_guardrails.claude_ml_context_isolation);
        if !is_auto
            && ml_isolation
            && crate::runner::targets::ml_work(&req.prompt, &[])
            && !req.model.as_deref().is_some_and(crate::dispatch_eval::ml_isolation::is_claude_identifier)
            && let Some(ml_m) = crate::runner::targets::ml_model(&req.provider)
            && !crate::runner::targets::ml_target(
                &req.provider,
                req.model.as_deref().unwrap_or_default(),
            )
        {
            req.model = Some(ml_m.to_owned());
        }
        if calibration
            && !is_auto
            && !SCHEDULE_TOOL_CAPABLE_PROVIDERS
                .iter()
                .any(|&kind| provider_aliases(kind).contains(&req.provider.as_str()))
        {
            return Err(NO_TOOL_CAPABLE_PROVIDER.into());
        }
        // Server-verified role from the stored routing; names never grant the exemption.
        let is_orchestrator = !calibration && run.execution_role().is_orchestrator();
        if let Some(context) = compute {
            return self.dispatch_compute(run, req, context, is_orchestrator, evidence.untraced());
        }
        let force_direct = calibration || run.core_id.is_some();
        let direct = force_direct || run.execution_mode == crate::schedules::ExecutionMode::Direct;
        let direct_auto = requested_auto && direct;
        let snapshot = if !direct_auto {
            self.cloud_snapshot.as_ref().and_then(|f| f()).map(|(status, providers)| {
                let status = admission::overlay_pacing_status(
                    &status,
                    toggle_state.as_ref(),
                    toggle_unavailable,
                )
                .unwrap_or(status);
                (std::sync::Arc::new(status), providers)
            })
        } else {
            None
        };
        let mut fallback_auto = requested_auto;
        let mut quota_fallback_from: Option<String> = None;
        let blind_review = run.compute.is_some_and(|c| c.blind_review);
        let pin = !is_auto && !direct_auto
            && (direct || run.use_schedule_provider || run.execution_mode == crate::schedules::ExecutionMode::Delegate);
        if pin {
            let (status, providers) = snapshot.as_ref().ok_or("schedule_snapshot_unavailable")?;
            let policy = admission::schedule_policy(&req, toggle_state.as_ref());
            let admitted = admission::admit_pin(
                &Snapshot { status, providers },
                &req.provider,
                req.model.as_deref(),
                req.effort.as_deref(),
                &policy,
                toggle_state.as_ref(),
                toggle_unavailable,
                run.compute.unwrap_or_default(),
                is_orchestrator,
                (self.memory_fn)(),
                (self.now_fn)(),
            );
            let ml_excluded = matches!(
                admitted.as_ref(),
                Err(code) if matches!(code.as_str(), "claude_ml_context_excluded" | "ml_provider_excluded")
            );
            let quota_exhausted = matches!(
                admitted.as_ref(),
                Err(code) if matches!(code.as_str(), "hard_cap" | "quota_exhausted" | "session_review_reserve")
            );
            if (requested_auto && admitted.is_err())
                || (!direct && !blind_review && run.use_schedule_provider && ml_excluded)
                || (!blind_review && quota_exhausted)
            {
                if quota_exhausted && !requested_auto {
                    eprintln!(
                        "[schedule_runner] schedule {} pinned provider '{}' quota-exhausted; falling back to auto",
                        run.schedule_id, req.provider
                    );
                    quota_fallback_from = Some(req.provider.clone());
                }
                req.provider = "auto".into();
                req.model = None;
                fallback_auto = true;
            } else {
                req.model = admitted?;
                if run.execution_mode == crate::schedules::ExecutionMode::Delegate
                    && req.model.is_none()
                    && let Some(kind) = admission::cloud_kind(&req.provider)
                {
                    req.model = crate::dispatch_eval::schedule_default(
                        kind, providers, status, &policy, req.effort.as_deref(), true,
                    )?;
                    if let Some(model) = req.model.as_deref() {
                        admission::check_cloud_pin(
                            &Snapshot { status, providers },
                            kind,
                            Some(model),
                            req.effort.as_deref(),
                            &policy,
                            run.compute.unwrap_or_default(),
                            is_orchestrator,
                            (self.now_fn)(),
                        )?;
                    }
                }
            }
        }
        if !direct {
            let (status, providers) = snapshot.ok_or("schedule_snapshot_unavailable")?;
            let route = self.routes.get().ok_or("schedule_routes_unavailable")?;
            let dispatched = route.dispatch(
                run,
                &req,
                fallback_auto,
                is_orchestrator,
                Default::default(),
                &Snapshot {
                    status: &status,
                    providers: &providers,
                },
                evidence.untraced(),
            );
            return match dispatched {
                Err(err)
                    if quota_fallback_from.is_some()
                        && (err.contains(NO_TOOL_CAPABLE_PROVIDER)
                            || err.contains("no_eligible_provider")
                            || err.contains("project_provider_unavailable")) =>
                {
                    Err("quota_exhausted".into())
                }
                other => other,
            };
        }
        let result = if direct_auto || quota_fallback_from.is_some() {
            self.execute_auto_on_tool_capable_cli(
                &req,
                is_orchestrator,
                quota_fallback_from.as_deref(),
                evidence,
            )
            .map_err(|err| {
                if quota_fallback_from.is_some()
                    && matches!(&err, PromptError::Unavailable(code) if code == NO_TOOL_CAPABLE_PROVIDER)
                {
                    PromptError::QuotaExhausted("quota_exhausted".into())
                } else {
                    err
                }
            })
        } else {
            let pinned_provider = req.provider.clone();
            match evidence.execute(&self.executor, &req) {
                Err(err @ PromptError::QuotaExhausted(_))
                    if !blind_review && schedule_can_fail_over(&err) =>
                {
                    eprintln!(
                        "[schedule_runner] schedule {} pinned provider '{}' returned quota_exhausted; falling back to auto",
                        run.schedule_id, pinned_provider
                    );
                    req.provider = "auto".into();
                    req.model = None;
                    self.execute_auto_on_tool_capable_cli(
                        &req,
                        is_orchestrator,
                        Some(&pinned_provider),
                        evidence,
                    )
                    .map_err(|fallback_err| {
                        if matches!(&fallback_err, PromptError::Unavailable(code) if code == NO_TOOL_CAPABLE_PROVIDER) {
                            err
                        } else {
                            fallback_err
                        }
                    })
                }
                other => other,
            }
        };
        match result {
            Ok(out) if calibration => {
                let store = self
                    .toggles
                    .as_ref()
                    .ok_or("calibration_store_unavailable")?;
                crate::calibration::record(store.state_dir(), &out.reply, (self.now_fn)())?;
                Ok(out.reply)
            }
            Ok(out) => Ok(run
                .routing
                .provider_reply(&out.provider, &out.model, &out.reply)),
            Err(err) => Err(err.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedules::{ExecutionMode, ScheduleDispatcher};

    fn test_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-04-20T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn test_snapshot() -> (Value, Value) {
        let as_of = "2026-04-20T12:00:00Z";
        let reset = "2026-04-20T18:00:00Z";
        let status = json!({
            "ok": true,
            "stale": false,
            "snapshot_at": as_of,
            "ram_used_pct": 40.0,
            "provider_pacing_modes": {},
            "meters": {
                "codex": {
                    "ok": true,
                    "as_of": as_of,
                    "five_hour": { "pct": 10.0, "resets_at": reset },
                    "weekly": { "pct": 20.0, "window_min": 10080, "resets_at": reset }
                },
                "claude": {
                    "ok": true,
                    "as_of": as_of,
                    "five_hour": { "pct": 10.0, "resets_at": reset },
                    "weekly": { "pct": 20.0, "window_min": 10080, "resets_at": reset }
                },
                "antigravity": {
                    "ok": true,
                    "as_of": as_of,
                    "five_hour": { "pct": 10.0, "resets_at": reset },
                    "weekly": { "pct": 20.0, "window_min": 10080, "resets_at": reset }
                }
            }
        });
        let providers = json!({
            "codex": { "enabled": true, "available": true, "installed": true, "authenticated": true },
            "openai": { "enabled": true, "available": true, "installed": true, "authenticated": true },
            "claude": { "enabled": true, "available": true, "installed": true, "authenticated": true },
            "agy": { "enabled": true, "available": true, "installed": true, "authenticated": true },
            "antigravity": { "enabled": true, "available": true, "installed": true, "authenticated": true }
        });
        (status, providers)
    }

    fn test_run(provider: &str, prompt: &str) -> crate::schedules::DueScheduleRun {
        crate::schedules::DueScheduleRun {
            schedule_id: "sched-quota-fallback".into(),
            name: "Quota Fallback Test".into(),
            occurrence_id: "occ-1".into(),
            run_number: 1,
            scheduled_for_ms: 0,
            prompt: prompt.into(),
            provider: Some(provider.into()),
            model: None,
            reasoning_effort: None,
            category: crate::schedules::ScheduleCategory::default(),
            execution_mode: ExecutionMode::Direct,
            target_thread_id: None,
            legacy_target: false,
            use_schedule_provider: true,
            compute: None,
            core_id: None,
            routing: Default::default(),
        }
    }

    struct QuotaFallbackExecutor {
        fail_provider: Option<&'static str>,
        recorded: Mutex<Vec<ResolvedPromptRequest>>,
    }

    impl PromptExecutor for QuotaFallbackExecutor {
        fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            self.recorded.lock().unwrap().push(request.clone());
            if self.fail_provider == Some(request.provider.as_str()) {
                return Err(PromptError::QuotaExhausted("quota_exhausted".into()));
            }
            Ok(PromptExecutionOutput {
                provider: request.provider.clone(),
                model: request
                    .model
                    .clone()
                    .unwrap_or_else(|| "test-model".to_owned()),
                reply: format!("ok-from-{}", request.provider),
                latency_ms: Some(1),
            })
        }
    }

    #[test]
    fn schedule_dispatch_direct_gives_every_provider_full_access_except_read_only_and_calibration() {
        use crate::runner::PermissionMode::{FullAccess, ReadOnly};
        let exec = Arc::new(QuotaFallbackExecutor {
            fail_provider: None,
            recorded: Mutex::new(Vec::new()),
        });
        let (status, providers) = test_snapshot();
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_schedule_test_memory()
            .with_now_fn(test_now)
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
        for provider in ["antigravity", "claude", "codex", "gemini"] {
            let mut run = test_run(provider, "Summarize today's commits");
            dispatcher.dispatch(&run).unwrap();
            run.routing.read_only = true;
            dispatcher.dispatch(&run).unwrap();
            run.routing.read_only = false;
            run.category = crate::schedules::ScheduleCategory::ModelCalibration;
            // Every provider runs calibration on an approved ML model, then fails to
            // save its report because this fixture has no store.
            assert_eq!(dispatcher.dispatch(&run).unwrap_err(), "calibration_store_unavailable");
            let calls = std::mem::take(&mut *exec.recorded.lock().unwrap());
            assert_eq!(calls[0].provider, provider);
            let access: Vec<_> = calls.iter().map(|call| call.agy_mode.access).collect();
            assert_eq!(access, [FullAccess, ReadOnly, ReadOnly], "{provider}");
            let model = calls[2].model.as_deref().unwrap_or_default();
            assert!(crate::runner::targets::ml_target(provider, model), "{provider}: {model}");
        }
    }

    #[test]
    fn pinned_codex_exhausted_pre_dispatch_falls_back_to_auto() {
        let exec = Arc::new(QuotaFallbackExecutor {
            fail_provider: None,
            recorded: Mutex::new(Vec::new()),
        });
        let (mut status, providers) = test_snapshot();
        status["meters"]["codex"]["weekly"]["pct"] = json!(100.0);
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_schedule_test_memory()
            .with_now_fn(test_now)
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
        let run = test_run("codex", "Summarize today's commits");

        let reply = dispatcher.dispatch(&run).expect("should fall back to auto");
        assert!(reply.contains("ok-from-"));
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_ne!(calls[0].provider, "codex");
    }

    #[test]
    fn pinned_codex_exhausted_on_dispatch_falls_back_to_auto() {
        let exec = Arc::new(QuotaFallbackExecutor {
            fail_provider: Some("codex"),
            recorded: Mutex::new(Vec::new()),
        });
        let (status, providers) = test_snapshot();
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_schedule_test_memory()
            .with_now_fn(test_now)
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
        let run = test_run("codex", "Summarize today's commits");

        let reply = dispatcher.dispatch(&run).expect("should fall back to auto");
        assert!(reply.contains("ok-from-"));
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].provider, "codex");
        assert_ne!(calls[1].provider, "codex");
    }

    #[test]
    fn pinned_codex_exhausted_all_providers_exhausted_fails_with_quota_exhausted() {
        let exec = Arc::new(QuotaFallbackExecutor {
            fail_provider: None,
            recorded: Mutex::new(Vec::new()),
        });
        let (mut status, providers) = test_snapshot();
        status["meters"]["codex"]["weekly"]["pct"] = json!(100.0);
        status["meters"]["claude"]["weekly"]["pct"] = json!(100.0);
        status["meters"]["antigravity"]["weekly"]["pct"] = json!(100.0);
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_schedule_test_memory()
            .with_now_fn(test_now)
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
        let run = test_run("codex", "Summarize today's commits");

        let seen = dispatcher.dispatch_observed(&run);
        assert_eq!(seen.submission, crate::schedules::Submission::NotSubmitted);
        let err = seen.result.expect_err("all providers exhausted");
        assert!(
            err.contains("quota_exhausted"),
            "expected quota_exhausted, got: {err}"
        );
        assert!(exec.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn pinned_codex_exhausted_ml_prompt_preserves_claude_ml_exclusion() {
        let exec = Arc::new(QuotaFallbackExecutor {
            fail_provider: None,
            recorded: Mutex::new(Vec::new()),
        });
        let (mut status, providers) = test_snapshot();
        status["meters"]["codex"]["weekly"]["pct"] = json!(100.0);
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_schedule_test_memory()
            .with_now_fn(test_now)
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
        let run = test_run("codex", "Tune Qwen RAG embeddings");

        dispatcher.dispatch(&run).expect("should fall back to antigravity");
        let calls = exec.recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].provider, "antigravity");
    }

    #[test]
    fn pinned_codex_blind_review_preserves_pin_on_quota_exhausted() {
        let exec = Arc::new(QuotaFallbackExecutor {
            fail_provider: Some("codex"),
            recorded: Mutex::new(Vec::new()),
        });
        let (mut status, providers) = test_snapshot();
        status["meters"]["codex"]["weekly"]["pct"] = json!(100.0);
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_schedule_test_memory()
            .with_now_fn(test_now)
            .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
        let mut run = test_run("codex", "Blind review PR #469");
        run.compute = Some(fw_core::policy_eval::compute::ComputeContext {
            blind_review: true,
            author_provider: Some(fw_core::policy_eval::compute::ProviderKind::Claude),
            ..Default::default()
        });

        let seen = dispatcher.dispatch_observed(&run);
        assert_eq!(seen.submission, crate::schedules::Submission::NotSubmitted);
        let err = seen.result.expect_err("blind review must not fall back to auto");
        assert!(
            err.contains("hard_cap") || err.contains("quota_exhausted"),
            "expected quota refusal, got: {err}"
        );
        assert!(exec.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn pinned_ml_schedule_honors_claude_ml_context_isolation_toggle() {
        use crate::toggles::{TOGGLES_FILE_NAME, ToggleStore};

        let dir = crate::storage::tests::TempDir::new("sched-ml-toggle");
        let toggles = ToggleStore::new(dir.path());
        let exec = Arc::new(QuotaFallbackExecutor {
            fail_provider: None,
            recorded: Mutex::new(Vec::new()),
        });
        let (status, providers) = test_snapshot();
        let dispatcher = PromptExecutorScheduleDispatcher::new(exec.clone())
            .with_toggle_store(toggles.clone())
            .with_schedule_test_memory()
            .with_now_fn(test_now)
            .with_cloud_fallback_snapshot(Arc::new(move || {
                Some((status.clone(), providers.clone()))
            }));

        let run_for = |provider: &str, model: &str| {
            let mut run = test_run(provider, "Tune Qwen RAG embeddings");
            run.model = Some(model.into());
            run
        };

        // Default (claude_ml_context_isolation = true):
        // - codex/gpt-6.2-sol promotes to gpt-6.3-astra
        // - agy/gemini-helium preserves gemini-helium
        // - claude/claude-opus-5-5 is rejected with claude_ml_context_excluded
        dispatcher.dispatch(&run_for("codex", "gpt-6.2-sol")).unwrap();
        assert_eq!(
            exec.recorded.lock().unwrap().pop().unwrap().model.as_deref(),
            Some("gpt-6.3-astra")
        );
        dispatcher.dispatch(&run_for("agy", "gemini-helium")).unwrap();
        assert_eq!(
            exec.recorded.lock().unwrap().pop().unwrap().model.as_deref(),
            Some("gemini-helium")
        );
        let err = dispatcher
            .dispatch(&run_for("claude", "claude-opus-5-5"))
            .expect_err("claude must be excluded while isolation is enabled");
        assert!(err.contains("claude_ml_context_excluded"), "got: {err}");

        // Disabled (claude_ml_context_isolation = false):
        // - codex/gpt-6.2-sol preserves gpt-6.2-sol (no ML promotion)
        // - claude/claude-opus-5-5 is admitted and preserves claude-opus-5-5
        toggles
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails": {"claude_ml_context_isolation": false}
                }))
                .unwrap(),
                1,
            )
            .unwrap();
        dispatcher.dispatch(&run_for("codex", "gpt-6.2-sol")).unwrap();
        let codex_call = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(
            (codex_call.provider.as_str(), codex_call.model.as_deref()),
            ("codex", Some("gpt-6.2-sol"))
        );
        dispatcher.dispatch(&run_for("claude", "claude-opus-5-5")).unwrap();
        let claude_call = exec.recorded.lock().unwrap().pop().unwrap();
        assert_eq!(
            (claude_call.provider.as_str(), claude_call.model.as_deref()),
            ("claude", Some("claude-opus-5-5"))
        );

        // Corrupt toggles.json fails closed:
        // - non-orchestrator codex is rejected by schedule admission (after ML promotion,
        //   so it returns scheduled_thread_provider_unavailable rather than ml_provider_excluded)
        // - claude is still rejected earlier with claude_ml_context_excluded
        std::fs::write(dir.path().join(TOGGLES_FILE_NAME), b"{corrupt").unwrap();
        let codex_err = dispatcher
            .dispatch(&run_for("codex", "gpt-6.2-sol"))
            .expect_err("corrupt toggles must fail closed for non-orchestrator schedules");
        assert_eq!(codex_err, "scheduled_thread_provider_unavailable");
        let seen = dispatcher.dispatch_observed(&run_for("claude", "claude-opus-5-5"));
        assert_eq!(seen.submission, crate::schedules::Submission::NotSubmitted);
        let err = seen.result.expect_err("corrupt toggles must fail closed");
        assert!(err.contains("claude_ml_context_excluded"), "got: {err}");
        assert!(exec.recorded.lock().unwrap().is_empty());
    }

    /// Takes the prompt, then answers HTTP 503.
    struct Overloaded(std::sync::atomic::AtomicUsize);

    impl crate::native_harness::ChatTransport for Overloaded {
        fn post_chat_completions(
            &self,
            _: &crate::native_harness::ChatTransportRequest,
        ) -> Result<crate::native_harness::ChatTransportResponse, crate::native_harness::NativeHarnessError>
        {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(crate::native_harness::ChatTransportResponse {
                status: 503,
                body: br#"{"error":{"message":"overloaded"}}"#.to_vec(),
            })
        }
    }

    /// Reports `Unavailable` after taking the prompt, or before when `refuse` is set.
    struct Unavailable {
        refuse: bool,
    }

    impl PromptExecutor for Unavailable {
        fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            Err(PromptError::Unavailable("overloaded".into()))
        }

        fn execute_with_handoff(
            &self,
            request: &ResolvedPromptRequest,
            _: Option<&PromptTraceStore>,
            _: Option<&AutoRoutePolicy>,
            handoff: &mut dyn FnMut(),
        ) -> Result<PromptExecutionOutput, PromptError> {
            if !self.refuse {
                handoff();
            }
            self.execute(request)
        }
    }

    #[test]
    fn a_failure_after_delivery_is_unknown_and_books_no_retry() {
        use crate::schedules::{OccurrenceStatus, ScheduleService, ScheduleStore};
        const SIX_HOURS_SECS: i64 = 6 * 60 * 60;
        // In the future, so the real finish time cannot pass the next cadence run.
        const START_MS: i64 = 4_000_000_000_000;
        let transport = Arc::new(Overloaded(Default::default()));
        let harness = HarnessPromptExecutor::loopback_only(
            default_loopback_prompt_endpoints(),
            Arc::new(NativeHarnessRunner::new(
                transport.clone(),
                Arc::new(crate::native_harness::MapSecretProvider::new()),
            )),
        );
        let custom = |refuse| SchedulePromptExecutor::Custom(Arc::new(Unavailable { refuse }));
        for (name, executor, expected) in [
            ("harness", SchedulePromptExecutor::Harness(harness), None),
            ("custom", custom(false), None),
            ("refused", custom(true), Some(0)),
        ] {
            let (status, providers) = test_snapshot();
            let mut dispatcher = PromptExecutorScheduleDispatcher::new(Arc::new(Unavailable { refuse: true }))
                .with_schedule_test_memory()
                .with_now_fn(test_now)
                .with_cloud_fallback_snapshot(Arc::new(move || Some((status.clone(), providers.clone()))));
            dispatcher.executor = executor;
            let seen = dispatcher.dispatch_observed(&test_run("qwen4", "Summarize today's commits"));
            let refused = seen.submission == crate::schedules::Submission::NotSubmitted;
            assert_eq!(refused, expected.is_some(), "{name}: only a refusal proves nothing was sent");
            let service = ScheduleService::new(ScheduleStore::in_memory(), Box::new(dispatcher));
            let request = serde_json::from_value(json!({
                "name": name, "prompt": "Summarize today's commits", "provider": "qwen4",
                "execution_mode": "direct",
                "cadence": {"kind": "interval", "interval_secs": SIX_HOURS_SECS},
            }))
            .unwrap();
            let id = service.store().create(request, START_MS).unwrap().id;
            assert_eq!(service.tick(START_MS + SIX_HOURS_SECS * 1_000).failed, 1, "{name}");
            let row = service.store().get(&id).unwrap().unwrap();
            let run = row.run_history.last().unwrap();
            assert_eq!(run.status, OccurrenceStatus::Failed, "{name}");
            assert_eq!(run.tool_calls_attempted, expected, "{name}: {:?}", run.summary);
            assert_eq!(row.retry.is_some(), expected.is_some(), "{name}");
        }
        assert_eq!(transport.0.load(Ordering::SeqCst), 2, "the harness reached its server");
    }
}
