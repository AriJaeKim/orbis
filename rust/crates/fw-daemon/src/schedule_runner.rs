use super::*;

#[path = "schedule_admission.rs"]
pub(crate) mod admission;
#[path = "schedule_compute.rs"]
mod compute;
#[path = "bounded_text/mod.rs"]
pub(crate) mod bounded_text;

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
        // Resolve device-only work before defaults, compute, Auto or console routing.
        if let Some(result) = bounded_text::dispatch(self, run) {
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
        let requested_auto = explicit_provider.is_none();
        let compute = run
            .compute
            .filter(|_| requested_auto && !calibration && run.core_id.is_none());
        // Calibration and classified auto ticks choose their own model and provider.
        let toggle_defaults =
            if !calibration && compute.is_none() && (requested_auto || explicit_model.is_none()) {
                self.toggles.as_ref().and_then(|store| store.load().ok())
            } else {
                None
            };
        let provider = explicit_provider
            .or_else(|| {
                toggle_defaults
                    .as_ref()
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
                explicit_model
                    .filter(|m| !m.eq_ignore_ascii_case("auto"))
                    .or_else(|| {
                        let kind = SCHEDULE_TOOL_CAPABLE_PROVIDERS
                            .into_iter()
                            .find(|&kind| provider_aliases(kind).contains(&provider.as_str()))?;
                        crate::dispatch_eval::model_for(
                            kind,
                            crate::dispatch_eval::ModelTier::MidWeight,
                        )
                        .map(|(model, _)| model.to_owned())
                    })
            }
        } else {
            explicit_model.or_else(|| {
                toggle_defaults
                    .as_ref()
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
            effort: run.reasoning_effort.clone(),
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: Some(crate::execution_journal::schedule_root(&run.occurrence_id)),
            permission_mode: None,
        };
        let is_auto = req.provider == "auto";
        // A schedule pinned to an ML-capable provider (e.g. `codex` or `agy`) without
        // an explicit ML model must promote to that provider's ML model (`gpt-6.3-astra`
        // / `gemini-4-neon`) rather than failing with `ml_provider_excluded`.
        if !is_auto
            && crate::runner::targets::ml_work(&req.prompt, &[])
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
            return self.dispatch_compute(run, req, context, is_orchestrator);
        }
        let force_direct = calibration || run.core_id.is_some();
        let direct = force_direct || run.execution_mode == crate::schedules::ExecutionMode::Direct;
        let direct_auto = requested_auto && direct;
        let snapshot = if !direct_auto {
            self.cloud_snapshot.as_ref().and_then(|f| f())
        } else {
            None
        };
        let mut fallback_auto = requested_auto;
        let pin = !is_auto && !direct_auto
            && (direct || run.use_schedule_provider || run.execution_mode == crate::schedules::ExecutionMode::Delegate);
        if pin {
            let (status, providers) = snapshot.as_ref().ok_or("schedule_snapshot_unavailable")?;
            let state = self.toggles.as_ref().and_then(|store| store.load().ok());
            let admitted = admission::admit_pin(
                &Snapshot { status, providers },
                &req.provider,
                req.model.as_deref(),
                &admission::schedule_policy(&req, state.as_ref()),
                run.compute.unwrap_or_default(),
                is_orchestrator,
                (self.memory_fn)(),
                (self.now_fn)(),
            );
            let ml_excluded = matches!(
                admitted.as_ref(),
                Err(code) if matches!(code.as_str(), "claude_ml_context_excluded" | "ml_provider_excluded")
            );
            let blind_review = run.compute.is_some_and(|c| c.blind_review);
            if (requested_auto && admitted.is_err())
                || (!direct && !blind_review && run.use_schedule_provider && ml_excluded)
            {
                req.provider = "auto".into();
                req.model = None;
                fallback_auto = true;
            } else {
                admitted?;
            }
        }
        if !direct {
            let (status, providers) = snapshot.ok_or("schedule_snapshot_unavailable")?;
            let route = self.routes.get().ok_or("schedule_routes_unavailable")?;
            return route.dispatch(
                run,
                &req,
                fallback_auto,
                is_orchestrator,
                Default::default(),
                &Snapshot {
                    status: &status,
                    providers: &providers,
                },
            );
        }
        let result = if direct_auto {
            self.execute_auto_on_tool_capable_cli(&req, is_orchestrator)
        } else {
            self.executor.execute(&req)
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
