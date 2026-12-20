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

    /// Apply Auto policy before pinning a single healthy text endpoint.
    pub(crate) fn preferred_text_delegate(
        &self,
        policy: &AutoRoutePolicy,
        eligible: impl Fn(&str) -> bool,
    ) -> Option<(&'static str, Self, String)> {
        self.ordered_loopback_candidates("auto", None, Some(policy))
            .into_iter()
            .filter(|ep| eligible(&ep.provider))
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

    pub(crate) fn delegate_endpoint(&self, provider: &str) -> Option<(Self, String)> {
        self.loopback_endpoints.iter()
            .filter(|ep| ep.provider == provider)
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

    pub(crate) fn execute_via_loopback_with_policy(
        &self,
        request: &ResolvedPromptRequest,
        auto_policy: Option<&AutoRoutePolicy>,
        reserved: Option<LocalConcurrencyPermit>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_loopback(request, auto_policy, reserved, None, &thread_prompt_interrupted)
    }

    pub(crate) fn execute_loopback(
        &self,
        request: &ResolvedPromptRequest,
        auto_policy: Option<&AutoRoutePolicy>,
        reserved: Option<LocalConcurrencyPermit>,
        trace: Option<&PromptTraceStore>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_loopback_with_handoff(request, auto_policy, reserved, trace, cancelled, &mut || {})
    }

    pub(super) fn execute_loopback_with_handoff(
        &self,
        request: &ResolvedPromptRequest,
        auto_policy: Option<&AutoRoutePolicy>,
        mut reserved: Option<LocalConcurrencyPermit>,
        trace: Option<&PromptTraceStore>,
        cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        let started = Instant::now();
        let Some(runner) = self.loopback_runner.as_ref() else {
            return Err(PromptError::Unavailable(format!(
                "no harness target configured for provider {}",
                request.provider
            )));
        };
        let deadline = runner.deadline().map_err(loopback_text::classify)?;
        let check = || {
            if cancelled() {
                Err(PromptError::InvalidInput("prompt_interrupted".into()))
            } else if Instant::now() >= deadline {
                Err(PromptError::Timeout("loopback_timeout".into()))
            } else {
                Ok(())
            }
        };
        check()?;
        loopback_text::validate(request)?;
        let candidates = self.ordered_loopback_candidates(
            &request.provider,
            request.model.as_deref(),
            auto_policy,
        );
        if candidates.is_empty() {
            return Err(PromptError::Unavailable(format!(
                "no harness target configured for provider {}",
                request.provider
            )));
        }

        let local_limit = auto_policy.map_or(self.local_concurrency.max_concurrent(), |p| {
            p.max_concurrent_local_requests
        });
        let mut last_err: Option<PromptError> = None;
        let mut busy_err: Option<PromptError> = None;
        let managed = fw_core::managed_policy::read_system_managed_policy()
            .map_err(|_| PromptError::Unavailable(crate::managed::UNAVAILABLE.into()))?;
        for endpoint in candidates {
            check()?;
            if !crate::managed::allows(managed.as_ref(), &endpoint.provider) {
                last_err = Some(PromptError::Unavailable(crate::managed::DENIED.into()));
                continue;
            }
            if !is_strict_ipv4_loopback_http_url(&endpoint.base_url) {
                last_err = Some(PromptError::Unavailable(
                    "loopback endpoint must use http://127.0.0.1:<port>".into(),
                ));
                continue;
            }
            if request.provider == "auto" {
                if is_local_provider(&endpoint.provider)
                    && !self
                        .local_concurrency
                        .is_available_with_limit(&endpoint.base_url, local_limit)
                {
                    busy_err = Some(PromptError::Busy(LOCAL_PROVIDER_BUSY_MESSAGE.to_owned()));
                    continue;
                }
                if endpoint.provider == COLAB_PROVIDER
                    && !self.local_concurrency.is_colab_available()
                {
                    busy_err = Some(PromptError::Busy(COLAB_PROVIDER_BUSY_MESSAGE.to_owned()));
                    continue;
                }
                if endpoint.provider == COLAB_PROVIDER
                    && let Some(checker) = self.colab_checker.as_ref()
                    && !checker.endpoint_available(&endpoint.base_url)
                {
                    if last_err.is_none() {
                        last_err = Some(PromptError::Unavailable("colab_unavailable_or_capped".into()));
                    }
                    continue;
                }
                if let Some(probe) = self.health_probe.as_ref()
                    && !probe.is_healthy(&endpoint.base_url)
                {
                    if last_err.is_none() {
                        last_err = Some(PromptError::Unavailable("loopback_probe_unhealthy".into()));
                    }
                    continue;
                }
            }
            let _slot_permit: Option<LocalConcurrencyPermit> =
                if is_local_provider(&endpoint.provider) {
                    match reserved.take().or_else(|| self.local_concurrency
                        .try_acquire_with_limit(&endpoint.base_url, local_limit))
                    {
                        Some(permit) => Some(permit),
                        None => {
                            busy_err = Some(PromptError::Busy(LOCAL_PROVIDER_BUSY_MESSAGE.to_owned()));
                            continue;
                        }
                    }
                } else if endpoint.provider == COLAB_PROVIDER {
                    match self.local_concurrency.try_acquire_colab() {
                        Some(permit) => Some(permit),
                        None => {
                            busy_err = Some(PromptError::Busy(COLAB_PROVIDER_BUSY_MESSAGE.to_owned()));
                            continue;
                        }
                    }
                } else {
                    None
                };
            // Trim a private copy so a failed endpoint cannot shrink the next attempt.
            let mut candidate;
            let request = if request.provider == "auto"
                && let Some(policy) = auto_policy
                && !policy.restore_windows.is_empty()
                && let Some(&window) = policy.restore_windows.get(&(
                    endpoint.provider.clone(), request.model.as_ref().unwrap_or(&endpoint.model).clone(),
                ))
            {
                candidate = request.clone();
                candidate.trim_for_restore(window)
                    .map_err(|code| PromptError::InvalidInput(code.into()))?;
                &candidate
            } else {
                request
            };
            let (mut chat_req, local_qwen) = loopback_text::packet(request, endpoint)?;
            if let (Some(tiers), Some(fw_dir)) =
                (colab_tiers_for_endpoint(endpoint), self.fw_dir.as_deref())
            {
                match read_colab_warm_bearer_key(fw_dir, tiers) {
                    Ok(Some(token)) => {
                        chat_req = chat_req.with_bearer_token(token);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        last_err = Some(err);
                        continue;
                    }
                }
            }
            check()?;
            Self::trace_dispatch(request, trace, &endpoint.provider, chat_req.target.model());
            let result = runner.complete_until(&chat_req, deadline, cancelled, handoff);
            // The runner enforces the transport deadline. A completed reply survives
            // expiry during parsing, but cancellation always wins.
            if cancelled() {
                return Err(PromptError::InvalidInput("prompt_interrupted".into()));
            }
            let result = result
                .map_err(loopback_text::classify)
                .and_then(|response| {
                    crate::native_harness::qwen::check_reply(&response, local_qwen)
                        .map_err(loopback_text::classify)?;
                    Ok(response)
                });
            match result {
                Ok(resp) => {
                    return Ok(PromptExecutionOutput {
                        reply: secrets::redact_string(&resp.content),
                        provider: endpoint.provider.clone(),
                        model: resp.model,
                        latency_ms: Some(elapsed_millis_u64(started)),
                    });
                }
                Err(err @ (PromptError::InvalidInput(_) | PromptError::ForbiddenModel(_))) => {
                    return Err(err);
                }
                Err(err) => {
                    if let (Some(store), Some(pid)) = (trace, request.prompt_id.as_deref())
                        && is_valid_thread_output_id(pid)
                    {
                        let provider = match endpoint.provider.as_str() {
                            "qwen4" => "Qwen4",
                            "bonsai" => "Bonsai",
                            "colab" => "Colab",
                            _ => "Loopback",
                        };
                        store.push_event(pid, PromptTraceEvent::new(
                            "status",
                            &format!("{provider} attempt failed"),
                            &retry_trace_detail(&err),
                            "running",
                            elapsed_millis_u64(started),
                        ));
                    }
                    last_err = Some(err);
                }
            }
        }
        check()?;
        // A skipped busy candidate must not mask an attempted provider's failure.
        let last_err = last_err.or(busy_err);
        Err(last_err.unwrap_or_else(|| {
            PromptError::Unavailable("no loopback inference server reachable".into())
        }))
    }
}

impl PromptExecutor for HarnessPromptExecutor {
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
mod tests {
    use super::*;
    use crate::auto_router::LoopbackHealthProbe;
    use crate::colab_routes::{
        ColabError, ColabRuntimeState, ColabSettingsRequest, ColabStartRequest, ColabStatus,
        GpuTier, RuntimeFleet, RuntimeInfo,
    };

    struct StaticColabController(ColabStatus);
    impl ColabController for StaticColabController {
        fn status(&self) -> Result<ColabStatus, ColabError> { Ok(self.0.clone()) }
        fn start(&self, _: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
            Err(ColabError::Unavailable("unused".into()))
        }
        fn stop(&self) -> Result<ColabStatus, ColabError> {
            Err(ColabError::Unavailable("unused".into()))
        }
        fn update_settings(&self, _: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
            Err(ColabError::Unavailable("unused".into()))
        }
    }

    struct AlwaysHealthyTcpProbe;
    impl LoopbackHealthProbe for AlwaysHealthyTcpProbe {
        fn is_healthy(&self, _base_url: &str, _timeout: Duration) -> bool { true }
    }

    struct RecordingTransport(Mutex<usize>);
    impl crate::native_harness::ChatTransport for RecordingTransport {
        fn post_chat_completions(
            &self,
            _request: &crate::native_harness::ChatTransportRequest,
        ) -> Result<crate::native_harness::ChatTransportResponse, NativeHarnessError> {
            *self.0.lock().unwrap() += 1;
            let body = concat!(
                r#"{"id":"chatcmpl-1","model":"qwen4","choices":[{"index":0,"#,
                r#""message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"#,
                r#""usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}"#
            )
            .as_bytes()
            .to_vec();
            Ok(crate::native_harness::ChatTransportResponse { status: 200, body })
        }
    }

    fn managed_status(state: ColabRuntimeState, health: &str) -> ColabStatus {
        ColabStatus {
            status: state, gpu_tier: Some(GpuTier::T4),
            settled_cu: Some(2.0), cap_cu: Some(20.0),
            daily_settled_cu: Some(2.0), daily_cu_cap: Some(20.0),
            fleet: Some(RuntimeFleet {
                max_concurrent_runtimes: 2,
                runtimes: vec![RuntimeInfo {
                    runtime_id: "t4-qwen4-abliterated".into(), tier: GpuTier::T4, status: state,
                    endpoint_url: Some(DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL.into()),
                    endpoint_health: health.into(), pinned: true, lease_id: Some("standing".into()),
                    job: Some("build".into()), busy: Some(false), idle_timeout_s: Some(60),
                    settled_cu: 2.0, committed_cu: Some(6.0), cu_per_hour: Some(1.32),
                    teardown_verified: false,
                }],
                cu_per_hour: Some(1.32), committed_cu: Some(6.0), active_workers: Some(0),
            }),
            ..ColabStatus::unknown()
        }
    }

    fn auto_prompt_request() -> ResolvedPromptRequest {
        ResolvedPromptRequest {
            prompt: "hello".into(), provider: "auto".into(), model: None, effort: None,
            project: None, attachments: Vec::new(), history: Vec::new(),
            prompt_id: None, permission_mode: None,
            agy_mode: Default::default(),
        }
    }

    #[test]
    fn shared_colab_dispatch_applies_live_probe_health_and_fails_closed_on_auth_failure() {
        let ep = LoopbackPromptEndpoint::new(
            COLAB_PROVIDER,
            DEFAULT_QWEN4_ABLITERATED_COLAB_T4_BASE_URL,
            DEFAULT_QWEN4_ABLITERATED_COLAB_MODEL,
        );
        let ctrl: Arc<dyn ColabController> = Arc::new(StaticColabController(managed_status(
            ColabRuntimeState::Running,
            "ready",
        )));
        let make_executor = |probe: fn(GpuTier) -> &'static str| {
            let transport = Arc::new(RecordingTransport(Mutex::new(0)));
            let runner = NativeHarnessRunner::new(transport.clone(), Arc::new(MapSecretProvider::new()));
            let exec = HarnessPromptExecutor::loopback_only(vec![ep.clone()], Arc::new(runner))
                .with_health_probe(Arc::new(CachedLoopbackHealthProbe::with_defaults(
                    Arc::new(AlwaysHealthyTcpProbe),
                )))
                .with_colab_checker(Arc::new(SharedColab::with_probe(ctrl.clone(), probe)));
            (exec, transport)
        };

        // Live-probed healthy funded runtime dispatches through HarnessPromptExecutor.
        let (healthy_exec, healthy_transport) = make_executor(|_| "healthy");
        assert!(healthy_exec.pin_delegate_endpoint(&ep).is_some());
        let out = healthy_exec
            .execute_via_loopback_with_policy(&auto_prompt_request(), Some(&AutoRoutePolicy::default()), None)
            .expect("healthy colab should dispatch");
        assert_eq!(out.provider, COLAB_PROVIDER);
        assert_eq!(*healthy_transport.0.lock().unwrap(), 1);

        // Fresh funded runtime ("ready") fails closed in HarnessPromptExecutor when live probe
        // returns "authorization required" or "unavailable".
        for failing_probe in [
            (|_| "authorization required") as fn(GpuTier) -> &'static str,
            (|_| "unavailable") as fn(GpuTier) -> &'static str,
        ] {
            let (blocked_exec, blocked_transport) = make_executor(failing_probe);
            assert!(blocked_exec.pin_delegate_endpoint(&ep).is_none());
            let err = blocked_exec
                .execute_via_loopback_with_policy(&auto_prompt_request(), Some(&AutoRoutePolicy::default()), None)
                .expect_err("failing live probe must block colab dispatch");
            assert!(
                matches!(err, PromptError::Unavailable(ref msg) if msg == "colab_unavailable_or_capped"),
                "unexpected error: {err:?}"
            );
            assert_eq!(*blocked_transport.0.lock().unwrap(), 0);
        }

        // Stale managed runtime (Unknown) stays fail-closed even if live probe reports healthy.
        let stale_ctrl: Arc<dyn ColabController> = Arc::new(StaticColabController(
            managed_status(ColabRuntimeState::Unknown, "unknown"),
        ));
        assert!(!SharedColab::with_probe(stale_ctrl, |_| "healthy").endpoint_available(&ep.base_url));
    }
}
