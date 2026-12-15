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
    pub(super) fn execute(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError> {
        match self {
            Self::Custom(executor) => executor.execute(request),
            Self::Harness(executor) => executor.execute(request),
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
pub(super) const SCHEDULE_TOOL_CAPABLE_PROVIDERS: [ProviderKind; 3] = [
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
    /// slot and `/v1/status` `provider_slots` counter as `/api/prompt` and `/api/adhoc`.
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
    ) -> Result<PromptExecutionOutput, PromptError> {
        let no_provider = || PromptError::Unavailable(NO_TOOL_CAPABLE_PROVIDER.to_owned());
        let (status, mut providers) = self
            .cloud_snapshot
            .as_ref()
            .and_then(|f| f())
            .ok_or_else(no_provider)?;
        for kind in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
            ProviderKind::Bonsai,
        ] {
            if !SCHEDULE_TOOL_CAPABLE_PROVIDERS.contains(&kind) {
                disable_provider_in_map(&mut providers, kind.as_str());
            }
        }
        let mut last = None;
        // Each pass picks the best quota-eligible tool-capable CLI; one whose binary is not
        // installed is excluded and the next eligible CLI is tried.
        for _ in 0..SCHEDULE_TOOL_CAPABLE_PROVIDERS.len() {
            let now = (self.now_fn)();
            let selection =
                select_auto_provider_for_policy(&status, &providers, RiskLevel::Medium, None, now)
                    .ok()
                    .or_else(|| {
                        if !is_orchestrator {
                            return None;
                        }
                        // Reuse the normal evaluator's reasons so critical RAM,
                        // disabled providers, and invalid telemetry still apply.
                        let request = DispatchEvalRequest {
                            task_kind: TaskKind::Implementation,
                            risk_level: RiskLevel::Medium,
                            scope_size: Some(ScopeSize::Medium),
                            author_provider: None,
                            touched_paths: None,
                        };
                        evaluate_at(&request, &status, &providers, None, now)
                            .considered_providers
                            .into_iter()
                            .find(|candidate| {
                                matches!(
                                    candidate.reason.as_str(),
                                    "provider_pacing_hold" | "hard_cap" | "session_review_reserve"
                                )
                            })
                            .and_then(|candidate| {
                                let model =
                                    candidate.model.filter(|model| !is_forbidden_model(model))?;
                                Some((candidate.provider.as_str().to_owned(), Some(model)))
                            })
                    });
            let Some((provider, model)) = selection else {
                break;
            };
            if !SCHEDULE_TOOL_CAPABLE_PROVIDERS
                .iter()
                .any(|&kind| provider_aliases(kind).contains(&provider.as_str()))
            {
                break;
            }
            // Use the selected provider's own model (or its default when none is chosen);
            // a per-schedule model only applies when the schedule pins a provider.
            let cloud_req = ResolvedPromptRequest {
                provider: provider.clone(),
                model,
                ..req.clone()
            };
            let result = self.executor.execute(&cloud_req).and_then(|out| {
                if out.reply.trim().is_empty() {
                    Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
                } else {
                    Ok(out)
                }
            });
            let missing = matches!(&result, Err(PromptError::Unavailable(m)) if m == "cli_not_found");
            if !missing {
                return result;
            }
            last = Some(result);
            disable_provider_in_map(&mut providers, &provider);
        }
        match last {
            Some(Err(PromptError::Unavailable(_))) | None => Err(no_provider()),
            Some(other) => other,
        }
    }
}

/// Marks `provider` (and its aliases) disabled in a providers map so re-selection skips it.
pub(crate) fn disable_provider_in_map(providers: &mut Value, provider: &str) {
    if !providers.is_object() {
        *providers = Value::Object(Map::new());
    }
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
        let entry = map
            .entry(name.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("enabled".to_owned(), Value::Bool(false));
        } else {
            let mut obj = Map::new();
            obj.insert("enabled".to_owned(), Value::Bool(false));
            *entry = Value::Object(obj);
        }
    }
}
