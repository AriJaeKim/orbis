//! Schedule dispatcher backed by a prompt executor.

use super::*;

/// [`crate::schedules::ScheduleDispatcher`] backed by a [`PromptExecutor`] (such as
/// [`HarnessPromptExecutor`]). Routes due schedules through the configured provider,
/// defaulting to `"auto"` when no provider is pinned. Direct auto runs require a tool-capable
/// CLI unless the compute phase declares text-only work. Explicit pins are honored.
pub(super) enum SchedulePromptExecutor {
    Custom(Arc<dyn PromptExecutor>),
    Harness(HarnessPromptExecutor),
}

impl SchedulePromptExecutor {
    pub(super) fn execute_with_handoff(
        &self,
        request: &ResolvedPromptRequest,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        match self {
            Self::Custom(executor) => executor.execute_with_handoff(request, None, None, handoff),
            Self::Harness(executor) => executor.execute_with_handoff(request, None, None, handoff),
        }
    }

    /// `handoff` is called when a provider may have taken the prompt.
    pub(super) fn execute_with_trace_and_handoff(
        &self,
        request: &ResolvedPromptRequest,
        trace: &PromptTraceStore,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        match self {
            Self::Custom(executor) => {
                executor.execute_with_handoff(request, Some(trace), None, handoff)
            }
            Self::Harness(executor) => {
                executor.execute_with_handoff(request, Some(trace), None, handoff)
            }
        }
    }
}

/// Supplies the live `(status, providers)` JSON used to pick the quota-aware tool-capable
/// CLI provider for a scheduled `"auto"` run.
pub type ScheduleCloudSnapshot = dyn Fn() -> Option<(Value, Value)> + Send + Sync;

pub struct PromptExecutorScheduleDispatcher {
    pub(crate) routes: crate::http::schedule_dispatch::Routes,
    pub(super) executor: SchedulePromptExecutor,
    pub(super) cli_timeout: Option<Duration>,
    pub(super) toggles: Option<crate::toggles::ToggleStore>,
    pub(super) cloud_snapshot: Option<Arc<ScheduleCloudSnapshot>>,
    pub(super) now_fn: fn() -> DateTime<Utc>,
    pub(super) memory_fn: fn() -> Option<crate::host::MemorySnapshot>,
}

/// Agent CLIs that can run shell, filesystem, git and `gh` tools. Unclassified schedules are
/// autonomous loops that need those tools, so they route only to these providers and never to
/// a toolless loopback chat endpoint (`qwen4`, `local`, `bonsai`, `colab`), which would reply
/// with invented command output instead of doing the work.
pub(crate) const SCHEDULE_TOOL_CAPABLE_PROVIDERS: [ProviderKind; 3] = [
    ProviderKind::Claude,
    ProviderKind::Codex,
    ProviderKind::Antigravity,
];

/// Error recorded when a scheduled `"auto"` run finds no eligible tool-capable CLI (all held,
/// over pace, disabled, not installed, or no live status snapshot).
pub(crate) const NO_TOOL_CAPABLE_PROVIDER: &str = "no_tool_capable_provider";

impl PromptExecutorScheduleDispatcher {
    #[must_use]
    pub fn new(executor: Arc<dyn PromptExecutor>) -> Self {
        Self {
            executor: SchedulePromptExecutor::Custom(executor),
            cli_timeout: None,
            toggles: None,
            routes: Default::default(),
            cloud_snapshot: None,
            now_fn: Utc::now,
            memory_fn: crate::host::sample_memory,
        }
    }

    /// Attach a [`crate::toggles::ToggleStore`] so due schedules without an explicit
    /// provider/model fall back to persisted `default_schedule_provider` and
    /// `default_schedule_model` settings before `"auto"`.
    #[must_use]
    pub fn with_toggle_store(mut self, toggles: crate::toggles::ToggleStore) -> Self {
        self.toggles = Some(toggles);
        self
    }

    #[cfg(test)]
    pub(super) fn with_now_fn(mut self, now_fn: fn() -> DateTime<Utc>) -> Self {
        self.now_fn = now_fn;
        self
    }

    /// Attach a live status/providers source so scheduled `"auto"` runs pick a quota-aware
    /// tool-capable CLI provider. Without it, `"auto"` runs fail with
    /// [`NO_TOOL_CAPABLE_PROVIDER`].
    #[must_use]
    pub fn with_cloud_fallback_snapshot(mut self, snapshot: Arc<ScheduleCloudSnapshot>) -> Self {
        self.cloud_snapshot = Some(snapshot);
        self
    }

    /// Share a [`LocalConcurrencyTracker`] with the daemon's prompt executor so
    /// scheduled autopilot runs on local/Colab share the exact same 1-task work
    /// slot and `/v1/status` `provider_slots` counter as `/v1/prompt` and `/v1/adhoc`.
    #[must_use]
    pub fn with_local_concurrency(mut self, tracker: Arc<LocalConcurrencyTracker>) -> Self {
        if let SchedulePromptExecutor::Harness(exec) = self.executor {
            self.executor = SchedulePromptExecutor::Harness(exec.with_local_concurrency(tracker));
        }
        self
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn with_loopback_endpoints(
        mut self,
        endpoints: Vec<LoopbackPromptEndpoint>,
    ) -> Self {
        if let SchedulePromptExecutor::Harness(exec) = self.executor {
            self.executor = SchedulePromptExecutor::Harness(exec.with_loopback_endpoints(endpoints));
        }
        self
    }

    /// Construct a schedule dispatcher backed by [`HarnessPromptExecutor`] with
    /// [`StdCliPromptRunner::for_scheduled`] so multi-step scheduled autopilot turns use
    /// [`SCHEDULED_CLI_PROMPT_TIMEOUT`] (bounded by [`CLI_PROMPT_TIMEOUT_ENV`] when set).
    #[must_use]
    pub fn for_harness(harness: Arc<HarnessService>, fw_dir: impl Into<PathBuf>) -> Self {
        let runner = StdCliPromptRunner::for_scheduled();
        let cli_timeout = runner.timeout();
        let executor = HarnessPromptExecutor::from_service(harness)
            .with_fw_dir(fw_dir)
            .with_cli_runner(Arc::new(runner));
        Self {
            executor: SchedulePromptExecutor::Harness(executor),
            cli_timeout: Some(cli_timeout),
            toggles: None,
            routes: Default::default(),
            cloud_snapshot: None,
            now_fn: Utc::now,
            memory_fn: crate::host::sample_memory,
        }
    }

    pub(crate) fn with_colab_controller(mut self, controller: Arc<dyn ColabController>) -> Self {
        if let SchedulePromptExecutor::Harness(exec) = self.executor {
            self.executor = SchedulePromptExecutor::Harness(exec.with_colab_controller(controller));
        }
        self
    }

    /// Return the scheduled CLI runner timeout when constructed via [`Self::for_harness`].
    #[must_use]
    pub fn cli_timeout(&self) -> Option<Duration> {
        self.cli_timeout
    }
}

impl PromptExecutorScheduleDispatcher {
    /// Run a scheduled `"auto"` request on the quota-aware tool-capable CLI chosen from the
    /// live snapshot. Toolless loopback providers are never selected; when no tool-capable
    /// CLI is eligible the run fails with [`NO_TOOL_CAPABLE_PROVIDER`].
    pub(super) fn execute_auto_on_tool_capable_cli(
        &self,
        req: &ResolvedPromptRequest,
        is_orchestrator: bool,
        exclude_provider: Option<&str>,
        evidence: &schedule_runner::tool_evidence::ToolEvidence,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let no_provider = || PromptError::Unavailable(NO_TOOL_CAPABLE_PROVIDER.to_owned());
        let (status, mut providers) = self
            .cloud_snapshot
            .as_ref()
            .and_then(|f| f())
            .ok_or_else(no_provider)?;
        if let Some(excluded) = exclude_provider {
            disable_provider_in_map(&mut providers, excluded);
        }
        let memory = (self.memory_fn)();
        let toggles = self.toggles.as_ref().map(ToggleStore::load).transpose();
        let toggle_unavailable = toggles.is_err();
        let state = toggles.ok().flatten();
        if toggle_unavailable && !is_orchestrator {
            return Err(no_provider());
        }
        let status = schedule_runner::admission::overlay_pacing_status(
            &status,
            state.as_ref(),
            toggle_unavailable,
        )
        .unwrap_or(status);
        let status = std::sync::Arc::new(status);
        let policy = schedule_runner::admission::schedule_policy(req, state.as_ref());
        let mut last = None;
        // A Settings default is preferred only while eligible. Explicit pins bypass Auto.
        let mut preferred = None;
        if req.provider != "auto" {
            match schedule_runner::admission::admit_pin(
                &Snapshot { status: &status, providers: &providers },
                &req.provider, req.model.as_deref(), req.effort.as_deref(), &policy,
                state.as_ref(), toggle_unavailable, Default::default(), is_orchestrator,
                memory, (self.now_fn)(),
            ) {
                Ok(model) => preferred = Some(ResolvedPromptRequest { model, ..req.clone() }),
                Err(_) => disable_provider_in_map(&mut providers, &req.provider),
            }
        }
        let attempts = SCHEDULE_TOOL_CAPABLE_PROVIDERS.len() + usize::from(preferred.is_some());
        for attempt in 0..attempts {
            let cloud_req = if let Some(preferred) = preferred.take() {
                preferred
            } else {
                let Some(route) = schedule_runner::admission::auto_cli(
                    &status, &providers, state.as_ref(), toggle_unavailable,
                    memory, is_orchestrator, (self.now_fn)(), &policy,
                ) else { break };
                let provider = route.provider.as_str();
                // Retries use their own admitted effort, including quota failover.
                let requested = req.effort.as_deref().filter(|level| {
                    attempt == 0 && exclude_provider.is_none() && *level != "auto"
                });
                let effort = prompt_provider_selection::supported_thread_effort(
                    requested, Some(&route.model), provider, &providers,
                );
                ResolvedPromptRequest {
                    provider: provider.into(),
                    model: Some(route.model),
                    effort: Some(effort.unwrap_or_else(|| route.effort.as_str().into())),
                    ..req.clone()
                }
            };
            let result = evidence.execute(&self.executor, &cloud_req).and_then(|out| {
                if out.reply.trim().is_empty() {
                    Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
                } else {
                    Ok(out)
                }
            });
            let Err(err) = result else { return result };
            if !schedule_can_fail_over(&err) {
                return Err(err);
            }
            if !matches!(&err, PromptError::Unavailable(m) if m == "cli_not_found") {
                last = Some(err);
            }
            disable_provider_in_map(&mut providers, &cloud_req.provider);
        }
        Err(last.unwrap_or_else(no_provider))
    }
}

/// A rejected login or unavailable transport may change endpoints within Auto.
pub(crate) fn schedule_can_fail_over(err: &PromptError) -> bool {
    match err {
        PromptError::Unavailable(code) => matches!(
            code.as_str(),
            "cli_not_found" | "cli_spawn_failed" | "cli_shell_unavailable"
                | "provider_home_unavailable" | "codex_api_unavailable"
                | "codex_api_profile_unavailable" | "harness_secret_missing"
                | "harness service unavailable" | "upstream_connect_failed"
                | "claude_ml_context_excluded" | "ml_provider_excluded"
        ) || code.starts_with("cli_spawn_failed: "),
        PromptError::Busy(_) => true,
        // A quota rejection before launch is safe. A CLI may exhaust quota mid-task.
        PromptError::QuotaExhausted(raw) => raw == "quota_exhausted",
        // Harness 502 responses carry a machine code. A generic backend error,
        // nonzero CLI exit, or write/read failure cannot prove non-execution.
        PromptError::Backend(raw) if matches!(
            raw.as_str(), "quota_exhausted" | "cli_not_found" | "cli_spawn_failed" | "launch_failed"
                | "upstream_connect_failed"
        ) => true,
        PromptError::Backend(raw) => CliExit::parse(raw).is_some_and(|exit| {
            matches!(exit.failure_category.as_str(), "auth_error" | "authentication")
        }),
        // Do not replay ambiguous timeouts or invalid requests.
        _ => false,
    }
}

/// Marks `provider` (and its aliases) disabled for this request so re-selection skips it.
/// An operator disable stays an operator disable.
pub(crate) fn disable_provider_in_map(providers: &mut Value, provider: &str) {
    if !providers.is_object() {
        *providers = Value::Object(Map::new());
    }
    let for_request = !ProviderKind::ALL.into_iter().any(|kind| {
        provider_aliases(kind).contains(&provider)
            && crate::dispatch_eval::provider_is_disabled_by_operator(providers, kind)
    });
    let Some(map) = providers.as_object_mut() else {
        return;
    };
    let mut names: Vec<&str> = vec![provider];
    for kind in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
        ProviderKind::Bonsai,
    ] {
        if provider_aliases(kind).contains(&provider) {
            names.extend_from_slice(provider_aliases(kind));
        }
    }
    for name in names {
        let entry = map.entry(name.to_owned()).or_insert(Value::Null);
        crate::dispatch_eval::disable_provider_entry(entry, for_request);
    }
}
