use super::*;

impl HarnessPromptExecutor {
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

    pub(in crate::web_host_routes) fn execute_loopback_with_handoff(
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
        let mut context_err = None;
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
            let request = if let Some(policy) = auto_policy
                && let Some(window) = {
                    let model = endpoint.selected_model(request);
                    let key = context_provider(&endpoint.provider, model);
                    policy.restore_windows.get(&(key.to_owned(), model.to_owned()))
                        .copied().or(policy.unregistered_window)
                }
            {
                candidate = request.clone();
                if let Err(err) = candidate.fit_loopback(window, &policy.loopback_history) {
                    context_err = Some(err);
                    continue;
                }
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
                Err(PromptError::InvalidInput(code))
                    if matches!(request.provider.as_str(), "auto" | "local" | "colab")
                        && code == "protected_context_too_large" =>
                {
                    context_err = Some(PromptError::InvalidInput(code));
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
        let last_err = last_err.or(busy_err).or(context_err);
        Err(last_err.unwrap_or_else(|| {
            PromptError::Unavailable("no loopback inference server reachable".into())
        }))
    }
}
