//! Harness-backed prompt executor construction and routing.

use super::*;

pub(super) fn default_loopback_prompt_runner(timeout: Duration) -> NativeHarnessRunner {
    let bounded_read = timeout.clamp(Duration::from_secs(1), LOOPBACK_PROMPT_READ_TIMEOUT);
    let transport = LoopbackHttpTransport::new(LoopbackHttpConfig {
        connect_timeout: LOOPBACK_PROMPT_CONNECT_TIMEOUT,
        write_timeout: LOOPBACK_PROMPT_WRITE_TIMEOUT,
        read_timeout: bounded_read,
        max_response_bytes: MAX_RESPONSE_BYTES,
    });
    let total_timeout = LOOPBACK_PROMPT_CONNECT_TIMEOUT
        .saturating_add(LOOPBACK_PROMPT_WRITE_TIMEOUT)
        .saturating_add(bounded_read);
    NativeHarnessRunner::new(Arc::new(transport), Arc::new(MapSecretProvider::new()))
        .with_request_timeout(total_timeout.min(timeout))
}

struct SharedColab {
    controller: Arc<dyn ColabController>,
    probe: fn(crate::colab_routes::GpuTier) -> &'static str,
}

impl SharedColab {
    fn new(controller: Arc<dyn ColabController>) -> Self {
        Self {
            controller,
            probe: crate::colab_routes::cached_runtime_health,
        }
    }

    #[cfg(test)]
    fn with_probe(
        controller: Arc<dyn ColabController>,
        probe: fn(crate::colab_routes::GpuTier) -> &'static str,
    ) -> Self {
        Self { controller, probe }
    }
}

impl ColabAvailabilityChecker for SharedColab {
    fn is_colab_available(&self) -> bool {
        self.endpoint_available("")
    }

    fn endpoint_available(&self, url: &str) -> bool {
        self.controller.status().is_ok_and(|status| {
            let mut status = status.sanitized();
            crate::colab_routes::apply_live_runtime_probes(&mut status, false, self.probe);
            check_cu_cap(&status).is_ok()
                && status
                    .fleet
                    .as_ref()
                    .is_some_and(|fleet| fleet.can_dispatch(&status, url))
        })
    }
}

/// Concrete [`PromptExecutor`] forwarding validated prompts to an attached
/// [`HarnessService`], falling back to [`CliPromptRunner`] for cloud CLI providers
/// (`claude`, `codex`, `gemini`) when no API-key target is configured, and falling
/// back to loopback-only (`127.0.0.1`) OpenAI-compatible servers (`qwen4`, `colab`,
/// `bonsai`, `local`, `auto`). Fails closed when missing or disabled.
#[derive(Clone)]
pub struct HarnessPromptExecutor {
    pub(crate) project_rules: Option<crate::project_rules::Source>,
    pub(super) harness: Option<Arc<HarnessService>>,
    pub(super) loopback_runner: Option<Arc<NativeHarnessRunner>>,
    pub(super) loopback_endpoints: Vec<LoopbackPromptEndpoint>,
    pub(super) cli_runner: Option<Arc<dyn CliPromptRunner>>,
    pub(super) fw_dir: Option<PathBuf>,
    pub(super) local_concurrency: Arc<LocalConcurrencyTracker>,
    pub(super) health_probe: Option<Arc<CachedLoopbackHealthProbe>>,
    pub(super) colab_checker: Option<Arc<dyn ColabAvailabilityChecker>>,
}

impl fmt::Debug for HarnessPromptExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HarnessPromptExecutor")
            .field("has_harness", &self.harness.is_some())
            .field("has_loopback_runner", &self.loopback_runner.is_some())
            .field("loopback_endpoints_count", &self.loopback_endpoints.len())
            .field("has_cli_runner", &self.cli_runner.is_some())
            .field("has_fw_dir", &self.fw_dir.is_some())
            .finish()
    }
}

pub(crate) fn is_qwen_model(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.trim().to_ascii_lowercase().starts_with("qwen"))
}

/// Resolve local aliases using the same model families as loopback dispatch.
pub(crate) fn context_provider<'a>(provider: &'a str, model: &str) -> &'a str {
    match provider {
        "local" | "bonsai" if is_qwen_model(Some(model)) => "qwen4",
        "local" | "qwen4" if infer_provider_from_model(model) == Some("bonsai") => "bonsai",
        _ => crate::model_registry::catalog_provider(provider),
    }
}

impl HarnessPromptExecutor {
    /// Wrap an optional [`HarnessService`]. `None` fails closed with [`PromptError::Unavailable`].
    #[must_use]
    pub fn new(harness: Option<Arc<HarnessService>>) -> Self {
        match harness {
            Some(service) => Self::from_service(service),
            None => Self::unavailable(),
        }
    }

    /// Construct an executor bound to a live [`HarnessService`] with default loopback
    /// OpenAI-compatible fallback endpoints (`127.0.0.1:8096`, `8099`, `8098`, `8089`)
    /// and default [`StdCliPromptRunner`] cloud CLI fallback.
    #[must_use]
    pub fn from_service(harness: Arc<HarnessService>) -> Self {
        let timeout = harness.config().request_timeout;
        let fw_dir = default_fw_dir();
        Self {
            harness: Some(harness),
            loopback_runner: Some(Arc::new(default_loopback_prompt_runner(timeout))),
            loopback_endpoints: default_loopback_prompt_endpoints(),
            cli_runner: Some(Arc::new(StdCliPromptRunner::default())),
            fw_dir,
            project_rules: None,
            local_concurrency: Arc::new(LocalConcurrencyTracker::default()),
            health_probe: Some(Arc::new(CachedLoopbackHealthProbe::with_defaults(Arc::new(
                TcpLoopbackHealthProbe,
            )))),
            colab_checker: None,
        }
    }

    /// Construct an explicitly unconfigured executor that always fails closed.
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            harness: None,
            loopback_runner: None,
            loopback_endpoints: Vec::new(),
            cli_runner: None,
            fw_dir: None,
            project_rules: None,
            local_concurrency: Arc::new(LocalConcurrencyTracker::default()),
            health_probe: None,
            colab_checker: None,
        }
    }

    /// Construct a standalone loopback-only executor with explicit endpoints and runner
    /// (ideal for deterministic tests and direct loopback dispatch).
    #[must_use]
    pub fn loopback_only(
        endpoints: Vec<LoopbackPromptEndpoint>,
        runner: Arc<NativeHarnessRunner>,
    ) -> Self {
        Self {
            harness: None,
            loopback_runner: Some(runner),
            loopback_endpoints: endpoints,
            cli_runner: None,
            fw_dir: None,
            project_rules: None,
            local_concurrency: Arc::new(LocalConcurrencyTracker::default()),
            health_probe: None,
            colab_checker: None,
        }
    }

    /// Override the loopback fallback endpoints (primarily for deterministic tests).
    #[must_use]
    pub fn with_loopback_endpoints(mut self, endpoints: Vec<LoopbackPromptEndpoint>) -> Self {
        self.loopback_endpoints = endpoints;
        if self.loopback_runner.is_none() {
            self.loopback_runner = Some(Arc::new(default_loopback_prompt_runner(
                LOOPBACK_PROMPT_READ_TIMEOUT,
            )));
        }
        self
    }

    /// Override the [`NativeHarnessRunner`] used for loopback fallback calls.
    #[must_use]
    pub fn with_loopback_runner(mut self, runner: Arc<NativeHarnessRunner>) -> Self {
        self.loopback_runner = Some(runner);
        self
    }

    /// Override the [`CliPromptRunner`] used when a cloud CLI provider has no API target.
    #[must_use]
    pub fn with_cli_runner(mut self, runner: Arc<dyn CliPromptRunner>) -> Self {
        self.cli_runner = Some(runner);
        self
    }

    /// Override the `.fleet-watch` directory used to locate Colab warm-server Bearer keys.
    #[must_use]
    pub fn with_fw_dir(mut self, fw_dir: impl Into<PathBuf>) -> Self {
        let dir = fw_dir.into();
        self.fw_dir = Some(dir);
        self
    }

    /// Override the cached loopback health probe used by `"auto"` routing.
    #[must_use]
    pub fn with_health_probe(mut self, probe: Arc<CachedLoopbackHealthProbe>) -> Self {
        self.health_probe = Some(probe);
        self
    }

    pub(crate) fn with_colab_controller(self, controller: Arc<dyn ColabController>) -> Self {
        self.with_colab_checker(Arc::new(SharedColab::new(controller)))
    }

    /// Override the Colab availability checker used by `"auto"` routing.
    #[must_use]
    pub fn with_colab_checker(mut self, checker: Arc<dyn ColabAvailabilityChecker>) -> Self {
        self.colab_checker = Some(checker);
        self
    }

    /// Override the per-server local concurrency tracker.
    #[must_use]
    pub fn with_local_concurrency(mut self, tracker: Arc<LocalConcurrencyTracker>) -> Self {
        self.local_concurrency = tracker;
        self
    }

    pub(super) fn loopback_candidates(
        &self,
        provider: &str,
        model: Option<&str>,
    ) -> Vec<&LoopbackPromptEndpoint> {
        match provider {
            "auto" => {
                let mut ordered: Vec<&LoopbackPromptEndpoint> = self
                    .loopback_endpoints
                    .iter()
                    .filter(|ep| is_local_provider(&ep.provider))
                    .collect();
                ordered.extend(
                    self.loopback_endpoints
                        .iter()
                        .filter(|ep| !is_local_provider(&ep.provider)),
                );
                ordered
            }
            "local" => self
                .loopback_endpoints
                .iter()
                .filter(|ep| matches!(ep.provider.as_str(), "local" | "qwen4" | "bonsai"))
                .collect(),
            "bonsai" if is_qwen_model(model) => {
                let mut ordered: Vec<&LoopbackPromptEndpoint> = self
                    .loopback_endpoints
                    .iter()
                    .filter(|ep| ep.provider == "qwen4")
                    .collect();
                ordered.extend(
                    self.loopback_endpoints
                        .iter()
                        .filter(|ep| ep.provider == "bonsai"),
                );
                ordered
            }
            "qwen4" | "colab" | "bonsai" => self
                .loopback_endpoints
                .iter()
                .filter(|ep| ep.provider == provider)
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn ordered_loopback_candidates(
        &self,
        provider: &str,
        model: Option<&str>,
        auto_policy: Option<&AutoRoutePolicy>,
    ) -> Vec<&LoopbackPromptEndpoint> {
        if provider == "auto"
            && let Some(policy) = auto_policy
        {
            let mut ordered = Vec::new();
            if policy.allows_tier(AutoRouteTier::Local) {
                ordered.extend(policy.order_tier_candidates(
                    self.loopback_endpoints
                        .iter()
                        .filter(|ep| is_local_provider(&ep.provider)),
                    |ep| ep.provider.as_str(),
                    |ep| ep.model.as_str(),
                    model,
                ));
            }
            if policy.allows_tier(AutoRouteTier::Colab) {
                ordered.extend(policy.order_tier_candidates(
                    self.loopback_endpoints
                        .iter()
                        .filter(|ep| ep.provider == "colab"),
                    |ep| ep.provider.as_str(),
                    |ep| ep.model.as_str(),
                    model,
                ));
            }
            return ordered;
        }
        self.loopback_candidates(provider, model)
    }

    /// Resolve against all configured endpoints before health or policy filtering.
    /// An unavailable text target must stay pinned, while cloud targets leave text routing alone.
    pub(crate) fn text_offload_target<'a>(&self, target: &'a str) -> Option<&'a str> {
        if let Some(provider) = crate::runner::targets::built_in_text(&target.to_ascii_lowercase()) {
            return Some(provider);
        }
        self.loopback_endpoints
            .iter()
            .any(|ep| ep.model.eq_ignore_ascii_case(target))
            .then_some(target)
    }

    /// Apply Auto policy before pinning a single healthy text endpoint.
    pub(crate) fn preferred_text_delegate(
        &self,
        policy: &AutoRoutePolicy,
        eligible: impl Fn(&str, &str) -> bool,
    ) -> Option<(&'static str, Self, String)> {
        self.ordered_loopback_candidates("auto", None, Some(policy))
            .into_iter()
            .filter(|ep| eligible(&ep.provider, &ep.model))
            .find_map(|ep| {
                let provider = match ep.provider.as_str() {
                    "qwen4" | "bonsai" if self.local_concurrency.is_available_with_limit(
                        &ep.base_url, policy.max_concurrent_local_requests,
                    ) => if ep.provider == "bonsai" { "bonsai" } else { "qwen4" },
                    "colab" if self.local_concurrency.is_colab_available() => "colab",
                    _ => return None,
                };
                let (executor, model) = self.pin_delegate_endpoint(ep)?;
                Some((provider, executor, model))
            })
    }

    pub(crate) fn delegate_endpoint(
        &self,
        provider: &str,
        requested: Option<&str>,
        allowed: impl Fn(&str) -> bool,
    ) -> Option<(Self, String)> {
        self.loopback_endpoints.iter()
            .filter(|ep| ep.provider == provider && requested.is_none_or(|id| id == ep.model) && allowed(&ep.model))
            .find_map(|ep| self.pin_delegate_endpoint(ep))
    }

    pub(super) fn pin_delegate_endpoint(
        &self,
        endpoint: &LoopbackPromptEndpoint,
    ) -> Option<(Self, String)> {
        self.loopback_runner.as_ref()?;
        if endpoint.provider == COLAB_PROVIDER
            && self.colab_checker.as_ref().is_some_and(|checker| !checker.endpoint_available(&endpoint.base_url))
        {
            return None;
        }
        if !is_strict_ipv4_loopback_http_url(&endpoint.base_url)
            || !self.health_probe.as_ref()?.is_healthy(&endpoint.base_url)
        {
            return None;
        }
        Some((self.clone().with_loopback_endpoints(vec![endpoint.clone()]), endpoint.model.clone()))
    }

    pub(crate) fn reserve_pinned_local(&self, limit: usize) -> Option<LocalConcurrencyPermit> {
        let [endpoint] = self.loopback_endpoints.as_slice() else { return None };
        self.local_concurrency.reserve_local_delegate(&endpoint.base_url, limit)
    }

}
mod loopback;

impl PromptExecutor for HarnessPromptExecutor {
    fn loopback_default(&self, provider: &str) -> Option<(&str, &str)> {
        if let Some((name, target)) = self
            .harness
            .as_ref()
            .filter(|h| h.config().enabled)
            .and_then(|h| h.config().targets.get_key_value(provider))
        {
            return Some((name, target.canonical_model()?));
        }
        let candidates = self.loopback_candidates(provider, None);
        let [endpoint] = candidates.as_slice() else { return None };
        Some((&endpoint.provider, &endpoint.model))
    }

    fn uses_cli_arguments(&self, request: &ResolvedPromptRequest, task_routed: bool) -> bool {
        self.selects_cli(request, task_routed)
    }

    fn append_project_rules(&self, project: Option<&str>, prompt: &mut String) {
        if let Some(source) = &self.project_rules {
            source.append(project, None, prompt);
        }
    }

    fn supports_local_auto_fallback(&self) -> bool {
        if let Some(service) = self.harness.as_ref()
            && !service.config().enabled
        {
            return false;
        }
        self.loopback_runner.is_some() && !self.loopback_endpoints.is_empty()
    }

    fn loopback_retry_available(&self, policy: &AutoRoutePolicy, model: Option<&str>) -> bool {
        self.supports_local_auto_fallback()
            && self.ordered_loopback_candidates("auto", model, Some(policy)).into_iter().any(|ep| {
                is_strict_ipv4_loopback_http_url(&ep.base_url)
                    && (ep.provider != COLAB_PROVIDER
                        || self.colab_checker.as_ref().is_none_or(|c| c.is_colab_available()))
                    && self.health_probe.as_ref().is_none_or(|p| p.is_healthy(&ep.base_url))
            })
    }

    fn vision_provider_available(&self, provider: &str) -> bool {
        self.harness.as_ref().is_none_or(|service| service.config().enabled)
            && self.cli_runner.as_ref().is_some_and(|runner| runner.vision_provider_available(provider))
    }

    fn provider_slot_snapshot(&self) -> Option<ProviderSlotSnapshot> {
        Some(self.local_concurrency.snapshot())
    }

    fn execute(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_trace(request, None)
    }

    fn execute_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_handoff(request, trace_store, None, &mut || {})
    }

    fn execute_auto_with_context(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        auto_policy: &AutoRoutePolicy,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_handoff(request, trace_store, Some(auto_policy), &mut || {})
    }

    fn execute_with_handoff(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        policy: Option<&AutoRoutePolicy>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_trace_and_policy(request, trace_store, policy, handoff)
    }
}

#[cfg(test)]
mod tests;
