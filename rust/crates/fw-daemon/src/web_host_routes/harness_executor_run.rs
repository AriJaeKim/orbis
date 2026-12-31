//! Harness prompt executor run loop with trace and policy.

use super::*;

impl HarnessPromptExecutor {
    fn native_target_selected(&self, request: &ResolvedPromptRequest, task_routed: bool) -> bool {
        let prefer_loopback = request.provider == "bonsai" && is_qwen_model(request.model.as_deref());
        !(task_routed || prefer_loopback)
            && self.harness.as_ref().is_some_and(|s| s.config().targets.contains_key(&request.provider))
    }

    pub(super) fn selects_cli(&self, request: &ResolvedPromptRequest, task_routed: bool) -> bool {
        self.cli_runner.is_some()
            && (fw_core::providers::codex_api_id(&request.provider).is_some()
                || request.attachments.iter().any(is_image_attachment)
                || (!self.native_target_selected(request, task_routed)
                    && matches!(request.provider.as_str(), "claude" | "codex" | "gemini" | "antigravity" | "agy")))
    }

    pub(super) fn trace_dispatch(
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        provider: &str,
        model: &str,
    ) {
        if let (Some(pid), Some(store)) = (request.prompt_id.as_deref(), trace_store) {
            store.push_event(
                pid.trim(),
                PromptTraceEvent::new("status", &format!("Dispatching to {provider}"), model, "running", 0)
                    .with_execution(json!({"provider": provider, "model": model})),
            );
        }
    }

    pub(super) fn execute_with_trace_and_policy(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        auto_policy: Option<&AutoRoutePolicy>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        if request.prompt.trim().is_empty() {
            return Err(PromptError::InvalidInput("empty prompt".into()));
        }
        if let Some(ref model) = request.model
            && is_forbidden_model(model)
        {
            return Err(PromptError::ForbiddenModel("forbidden model".into()));
        }

        if request.prompt.len() > MAX_PROMPT_BODY_BYTES {
            return Err(PromptError::InvalidInput("prompt_too_large".into()));
        }

        if request.provider != "auto" {
            crate::managed::check(&request.provider)
                .map_err(|(_, code)| PromptError::Unavailable(code.into()))?;
        }
        // An explicit API profile must never fall through to an OAuth or
        // similarly named native-harness target, even if no key is available.
        if fw_core::providers::codex_api_id(&request.provider).is_some() {
            let runner = self.cli_runner.as_ref()
                .filter(|_| self.harness.as_ref().is_none_or(|s| s.config().enabled))
                .ok_or_else(|| PromptError::Unavailable("codex_api_unavailable".into()))?;
            return runner.run_with_handoff(request, trace_store, handoff);
        }

        if request.attachments.iter().any(is_image_attachment) {
            let runner = self.cli_runner.as_ref().filter(|_| {
                is_vision_provider(&request.provider)
                    && self.harness.as_ref().is_none_or(|service| service.config().enabled)
            }).ok_or_else(vision_unavailable)?;
            return runner.run_with_handoff(request, trace_store, handoff).map_err(|err| match err {
                PromptError::Unavailable(_) => vision_unavailable(),
                other => other,
            });
        }

        let trace_prompt_id = request
            .prompt_id
            .as_deref()
            .map(str::trim)
            .filter(|id| is_valid_thread_output_id(id));
        let started = Instant::now();

        if let Some(service) = self.harness.as_ref() {
            let config = service.config();
            if !config.enabled {
                return Err(PromptError::Unavailable(
                    "native harness is disabled".into(),
                ));
            }
            // Named targets do not accept effort from a task rule.
            if self.native_target_selected(request, auto_policy.is_some_and(|p| p.task_routing_applied))
                && let Some(target) = config.targets.get(&request.provider)
            {
                let Some(model) = request
                    .model
                    .clone()
                    .or_else(|| target.canonical_model().map(str::to_owned))
                else {
                    return Err(PromptError::InvalidInput(
                        "model is required for configured harness target".into(),
                    ));
                };
                if is_forbidden_model(&model) {
                    return Err(PromptError::ForbiddenModel("forbidden model".into()));
                }

                let candidate = request.for_endpoint(auto_policy, &request.provider, &model)?;
                let request = candidate.as_ref();
                let local_qwen = crate::native_harness::qwen::applies(
                    &request.provider, &target.provider_target(&model), target.canonical_model(),
                );
                if local_qwen {
                    loopback_text::validate(request)?;
                }
                let _slot_permit: Option<LocalConcurrencyPermit> =
                    if is_local_provider(&request.provider) {
                        let limit = auto_policy.map_or(
                            self.local_concurrency.max_concurrent(),
                            |p| p.max_concurrent_local_requests,
                        );
                        match self
                            .local_concurrency
                            .try_acquire_with_limit(&target.base_url, limit)
                        {
                            Some(permit) => Some(permit),
                            None => {
                                if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                                    store.push_event(
                                        pid,
                                        PromptTraceEvent::new(
                                            "error",
                                            "Error",
                                            PROVIDER_BUSY_ERROR_CODE,
                                            "error",
                                            elapsed_millis_u64(started),
                                        ),
                                    );
                                }
                                return Err(PromptError::Busy(
                                    LOCAL_PROVIDER_BUSY_MESSAGE.to_owned(),
                                ));
                            }
                        }
                    } else if request.provider == COLAB_PROVIDER {
                        match self.local_concurrency.try_acquire_colab() {
                            Some(permit) => Some(permit),
                            None => {
                                if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                                    store.push_event(
                                        pid,
                                        PromptTraceEvent::new(
                                            "error",
                                            "Error",
                                            PROVIDER_BUSY_ERROR_CODE,
                                            "error",
                                            elapsed_millis_u64(started),
                                        ),
                                    );
                                }
                                return Err(PromptError::Busy(
                                    COLAB_PROVIDER_BUSY_MESSAGE.to_owned(),
                                ));
                            }
                        }
                    } else {
                        None
                    };

                let payload = serde_json::to_vec(&json!({
                    "target": request.provider,
                    "model": model,
                    "prompt": request.prompt,
                }))
                .map_err(|e| PromptError::InvalidInput(e.to_string()))?;

                Self::trace_dispatch(request, trace_store, &request.provider, &model);

                let resp = service.handle_with_history(
                    &payload, &request.history, &thread_prompt_interrupted, handoff,
                );
                if thread_prompt_interrupted() {
                    return Err(PromptError::InvalidInput("prompt_interrupted".into()));
                }
                let parsed: Value = serde_json::from_slice(&resp.body)
                    .map_err(|e| PromptError::Backend(format!("invalid harness response: {e}")))?;

                if resp.status == 200 {
                    let reply = parsed
                        .get("content")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            PromptError::Backend("missing content in harness response".into())
                        })?
                        .to_owned();
                    let served_model = parsed
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or(&model)
                        .to_owned();
                    let latency_ms = parsed.get("elapsed_ms").and_then(Value::as_u64);
                    if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                        store.push_event(
                            pid,
                            PromptTraceEvent::new(
                                "done",
                                "Done",
                                &reply,
                                "ok",
                                latency_ms.unwrap_or_else(|| elapsed_millis_u64(started)),
                            ),
                        );
                    }
                    return Ok(PromptExecutionOutput {
                        reply,
                        provider: request.provider.clone(),
                        model: served_model,
                        latency_ms,
                    });
                }

                let code = parsed
                    .get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(Value::as_str)
                    .unwrap_or("harness_error");
                if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
                    store.push_event(
                        pid,
                        PromptTraceEvent::new(
                            "error",
                            "Error",
                            code,
                            "error",
                            elapsed_millis_u64(started),
                        ),
                    );
                }
                if let Some(status) = parsed["error"]["upstream_status"].as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|status| local_qwen || *status == 413)
                {
                    return Err(loopback_text::classify(NativeHarnessError::HttpStatus {
                        status, message: String::new(),
                    }));
                }
                return match resp.status {
                    400 | 413 => Err(PromptError::InvalidInput(code.to_owned())),
                    403 => Err(PromptError::ForbiddenModel(code.to_owned())),
                    429 | 503 => Err(PromptError::Unavailable(code.to_owned())),
                    504 => Err(PromptError::Timeout(code.to_owned())),
                    _ => Err(PromptError::Backend(code.to_owned())),
                };
            }
        } else if self.loopback_runner.is_none() && self.cli_runner.is_none() {
            return Err(PromptError::Unavailable(
                "harness service unavailable".into(),
            ));
        }

        if self.selects_cli(request, auto_policy.is_some_and(|p| p.task_routing_applied))
            && let Some(cli_runner) = self.cli_runner.as_ref()
        {
            return cli_runner.run_with_handoff(request, trace_store, handoff);
        }

        let result = self.execute_loopback_with_handoff(
            request, auto_policy, None, trace_store, &thread_prompt_interrupted, handoff,
        );
        if let (Some(pid), Some(store)) = (trace_prompt_id, trace_store) {
            match &result {
                Ok(out) => store.push_event(
                    pid,
                    PromptTraceEvent::new(
                        "done",
                        "Done",
                        &out.reply,
                        "ok",
                        out.latency_ms.unwrap_or_else(|| elapsed_millis_u64(started)),
                    ),
                ),
                Err(err) => store.push_event(
                    pid,
                    PromptTraceEvent::new(
                        "error",
                        "Error",
                        &err.to_string(),
                        "error",
                        elapsed_millis_u64(started),
                    ),
                ),
            }
        }
        result
    }
}
