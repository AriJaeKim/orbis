/// Injectable backend that executes validated prompts for `POST /v1/prompt`.
pub trait PromptExecutor: Send + Sync {
    /// Concrete target used when an explicit local request omits its model.
    fn loopback_default(&self, _provider: &str) -> Option<(&str, &str)> {
        None
    }

    /// Only argv-based prompt transports need the CLI handoff preflight.
    fn uses_cli_arguments(&self, _request: &ResolvedPromptRequest, _task_routed: bool) -> bool {
        false
    }

    /// Byte budget for history formatted by `format_history_with_budget`. `None`
    /// means the transport sends the request's own history messages.
    fn history_limit(&self, request: &ResolvedPromptRequest, task_routed: bool) -> Option<usize> {
        self.uses_cli_arguments(request, task_routed)
            .then(|| cli_history_limit(&request.prompt))
    }

    /// Apply once before policy evaluation so retries use the same rule snapshot.
    fn append_project_rules(&self, _project: Option<&str>, _prompt: &mut String) {}

    fn execute(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError>;

    /// Execute a validated prompt while optionally emitting real-time [`PromptTraceEvent`]
    /// entries into `trace_store` when `request.prompt_id` is set.
    fn execute_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let _ = trace_store;
        self.execute(request)
    }

    /// Execute a validated `"auto"` prompt honoring [`AutoRoutePolicy`] constraints.
    /// Defaults to [`PromptExecutor::execute_with_trace`] for custom/mock executors.
    fn execute_auto_with_context(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        auto_policy: &AutoRoutePolicy,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let _ = auto_policy;
        self.execute_with_trace(request, trace_store)
    }

    /// Report submission only after local admission. Opaque executors are treated
    /// conservatively: once called, a transport failure may have followed delivery.
    fn execute_with_handoff(
        &self,
        request: &ResolvedPromptRequest,
        trace: Option<&PromptTraceStore>,
        policy: Option<&AutoRoutePolicy>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        handoff();
        match policy {
            Some(policy) => self.execute_auto_with_context(request, trace, policy),
            None => self.execute_with_trace(request, trace),
        }
    }

    /// Whether this executor supports direct `"auto"` loopback fallback when cloud
    /// quota evaluation yields no eligible cloud provider (e.g. unconfigured or all
    /// cloud providers capped/held). Defaults to `false` so generic/cloud executors
    /// fail closed with `503 no_eligible_provider`.
    fn supports_local_auto_fallback(&self) -> bool {
        false
    }

    /// Probe only after a failed Auto attempt.
    fn loopback_retry_available(&self, _policy: &AutoRoutePolicy, _model: Option<&str>) -> bool {
        self.supports_local_auto_fallback()
    }

    /// Whether this executor can dispatch an image to the selected cloud provider.
    fn vision_provider_available(&self, provider: &str) -> bool {
        is_vision_provider(provider)
    }

    /// Optional live snapshot of per-provider work-slot occupancy for `/v1/status` diagnostics.
    fn provider_slot_snapshot(&self) -> Option<ProviderSlotSnapshot> {
        None
    }
}
