use super::*;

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
        windows.default_provider = self
            .toggles
            .as_ref()
            .and_then(|store| store.load().ok())
            .and_then(|toggles| toggles.default_schedule_provider)
            .map(|provider| provider.trim().to_ascii_lowercase())
            .filter(|provider| !provider.is_empty());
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
        let calibration = run.category == crate::schedules::ScheduleCategory::ModelCalibration;
        if calibration {
            crate::calibration::check_memory(crate::host::sample_memory())?;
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
        // Calibration must never inherit a toolless default from unrelated schedules.
        let toggle_defaults =
            if !calibration && (explicit_provider.is_none() || explicit_model.is_none()) {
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
            prompt_id: None,
            permission_mode: None,
        };
        let is_auto = req.provider == "auto";
        if calibration
            && !is_auto
            && !SCHEDULE_TOOL_CAPABLE_PROVIDERS
                .iter()
                .any(|&kind| provider_aliases(kind).contains(&req.provider.as_str()))
        {
            return Err(NO_TOOL_CAPABLE_PROVIDER.into());
        }
        let is_orchestrator = !calibration
            && crate::schedules::is_orchestrator(&run.name, run.target_thread_id.as_deref());
        let force_direct = calibration || run.core_id.is_some();
        let snapshot = self.cloud_snapshot.as_ref().and_then(|f| f());
        let executor = self.executor.as_executor();
        // Console dispatch already enters the web adapter. Direct and delegated
        // Auto runs require a CLI even when a local chat backend is available.
        let fallback = if is_auto
            && (force_direct || run.execution_mode != crate::schedules::ExecutionMode::Console)
        {
            let (status, providers) = snapshot.as_ref().ok_or(NO_TOOL_CAPABLE_PROVIDER)?;
            let dir = self.toggles.as_ref().map(ToggleStore::state_dir);
            let policy = dir.map(AutoPolicyStore::new);
            let eval = dir.map(ProviderEvalStore::new);
            let admission = runtime_admission::Admission {
                prompt: &req.prompt,
                touched_paths: &[],
                requested_model: req.model.take().filter(|m| !m.eq_ignore_ascii_case("auto")),
                has_image: false,
                executor: Some(executor),
                auto_policy: policy.as_ref(),
                provider_eval: eval.as_ref(),
                toggles: self.toggles.as_ref(),
                tools_required: true,
                orchestrator: is_orchestrator,
            };
            let route = admission
                .assemble_and_route(&Snapshot { status, providers }, (self.now_fn)())
                .map_err(|err| match err {
                    runtime_admission::Denial::Code(code) => code.to_owned(),
                    runtime_admission::Denial::Vision(err) => err.to_string(),
                })?;
            #[cfg(test)]
            super::SCHEDULE_RISK.set(Some(route.fallback.policy.is_high_risk));
            req.provider = route.provider;
            req.model = route.model;
            req.effort = route.effort.or(req.effort);
            Some(route.fallback)
        } else {
            None
        };
        if (force_direct || run.execution_mode != crate::schedules::ExecutionMode::Console)
            && !is_auto
            && !is_orchestrator
            && let Some((status, providers)) = snapshot.as_ref()
        {
            check_provider(status, providers, &req.provider, (self.now_fn)())?;
        }
        if !force_direct && run.execution_mode != crate::schedules::ExecutionMode::Direct {
            let route = self.routes.get().ok_or("schedule_routes_unavailable")?;
            let (status, providers) = snapshot.ok_or("schedule_snapshot_unavailable")?;
            return route.dispatch(
                run,
                &req,
                &Snapshot {
                    status: &status,
                    providers: &providers,
                },
            );
        }
        let result = if let Some(ctx) = fallback {
            execute_auto_with_fallback(executor, &req, None, &ctx)
                .map(|success| success.output)
                .map_err(|failure| failure.code(false).to_owned())
        } else {
            executor.execute(&req).map_err(|err| err.to_string())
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
            Ok(out) => Ok(format!("[{}/{}] {}", out.provider, out.model, out.reply)),
            Err(err) => Err(err),
        }
    }
}

pub(super) fn check_provider(
    status: &Value,
    providers: &Value,
    provider: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    if endpoint_is_held(status, providers, None, provider) {
        return Err(format!("provider '{}' is on pacing hold", provider));
    }
    if let Some(kind) = [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ]
    .into_iter()
    .find(|&kind| provider_aliases(kind).contains(&provider))
        && crate::dispatch_eval::known_quota_exhausted(status, kind, now)
    {
        return Err(format!("provider '{}' has used all of its quota", provider));
    }
    Ok(())
}
