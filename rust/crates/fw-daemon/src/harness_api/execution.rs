use super::*;

fn elapsed_ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn usage_json(usage: &NormalizedTokenUsage) -> Value {
    json!({
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "total_tokens": usage.total_tokens,
    })
}

impl HarnessService {
    fn publish(&self, event: LiveEvent) {
        if let Some(bus) = &self.events {
            bus.publish(event);
        }
    }

    /// Run a prepared prompt and build the response. Emits one started and one finished
    /// event; neither carries prompt or completion text.
    pub fn execute(&self, prompt: PreparedPrompt) -> Response {
        self.execute_cancellable(prompt, &|| false, &mut || {})
    }

    fn execute_cancellable(
        &self,
        mut prompt: PreparedPrompt,
        cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
    ) -> Response {
        let hermes = if prompt.target == "hermes" {
            let Some(policy) = self.hermes.as_ref() else { return error(403, "hermes_disabled") };
            Some(policy)
        } else {
            if let Some(worker) = self.config.targets.get("hermes")
                && let Ok(listener) = worker.provider_target("model").validate()
                && let Ok(endpoint) = prompt.request.target.validate()
                && endpoint.is_loopback()
                && endpoint.port() == listener.port()
            {
                return error(400, "reserved_hermes_port");
            }
            None
        };
        let configured = self.config.targets.get(&prompt.target).and_then(HarnessTarget::canonical_model);
        let local_qwen = qwen::applies(&prompt.target, &prompt.request.target, configured);
        if local_qwen && let Err(err) = qwen::prepare(&mut prompt.request) {
            let failure = classify(&err, Duration::ZERO, self.config.request_timeout);
            return error(failure.status, failure.code);
        }
        if cancelled() {
            return error(409, "prompt_interrupted");
        }
        let PreparedPrompt {
            request_id,
            target,
            event_model: model,
            request,
            context_action,
            pending_lifecycle,
        } = prompt;
        let restore_guard = match pending_lifecycle.map(context::NativePlan::begin).transpose() {
            Ok(guard) => guard,
            Err(response) => return response,
        };
        self.publish(LiveEvent::HarnessPromptStarted {
            request_id: request_id.clone(),
            target: target.clone(),
            model: model.clone(),
        });
        let started = Instant::now();
        let result = self.runner.deadline().and_then(|deadline| {
            self.runner.complete_until(&request, deadline, cancelled, handoff, hermes)
        }).and_then(|response| {
            if local_qwen {
                qwen::check_reply(&response, local_qwen)?;
            }
            Ok(response)
        });
        drop(request);
        match (result.is_ok(), restore_guard) {
            (true, Some(guard)) => guard.confirm(),
            (_, guard) => drop(guard),
        }
        let elapsed = started.elapsed();
        let ms = elapsed_ms(elapsed);
        match result {
            Ok(NativeChatResponse {
                model: served_model,
                content,
                finish_reason,
                usage,
                ..
            }) => {
                self.totals
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_ok(&usage);
                self.publish(LiveEvent::HarnessPromptFinished {
                    request_id: request_id.clone(),
                    target: target.clone(),
                    model: model.clone(),
                    outcome: "ok".into(),
                    elapsed_ms: ms,
                    upstream_status: None,
                    prompt_tokens: usage.prompt_tokens,
                    completion_tokens: usage.completion_tokens,
                    total_tokens: usage.total_tokens,
                });
                json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "request_id": request_id,
                        "target": target,
                        "model": redact_text(&served_model),
                        "content": redact_text(&content),
                        "finish_reason": finish_reason.as_deref().map(redact_text),
                        "usage": usage_json(&usage),
                        "context_action": context_action,
                        "elapsed_ms": ms,
                    }),
                )
            }
            Err(err) => {
                let failure = if cancelled() {
                    Failure { status: 409, code: "prompt_interrupted", upstream_status: None }
                } else {
                    classify(&err, elapsed, self.config.request_timeout)
                };
                {
                    let mut totals = self.totals.lock().unwrap_or_else(|e| e.into_inner());
                    totals.prompts_failed = totals.prompts_failed.saturating_add(1);
                }
                self.publish(LiveEvent::HarnessPromptFinished {
                    request_id: request_id.clone(),
                    target,
                    model,
                    outcome: failure.code.into(),
                    elapsed_ms: ms,
                    upstream_status: failure.upstream_status,
                    prompt_tokens: None,
                    completion_tokens: None,
                    total_tokens: None,
                });
                let mut err_obj = Map::new();
                err_obj.insert("code".into(), json!(failure.code));
                if let Some(status) = failure.upstream_status {
                    err_obj.insert("upstream_status".into(), json!(status));
                }
                json_response(
                    failure.status,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "error": Value::Object(err_obj),
                        "request_id": request_id,
                        "elapsed_ms": ms,
                    }),
                )
            }
        }
    }

    /// Validate, reserve a slot, and run one request synchronously.
    pub fn handle(self: &Arc<Self>, body: &[u8]) -> Response {
        self.handle_with_history(body, &[], &|| false, &mut || {})
    }

    pub(crate) fn handle_with_history(
        self: &Arc<Self>, body: &[u8], history: &[ChatMessage], cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
    ) -> Response {
        let mut prepared = match self.prepare(body) {
            Ok(p) => p,
            Err(r) => return r,
        };
        if !history.is_empty() {
            prepared.request.messages.splice(..0, history.iter().cloned());
            if validate_chat_request(&prepared.request).is_err() {
                return error(400, "invalid_request");
            }
        }
        let Some(_slot) = self.try_acquire() else {
            return error(429, "harness_busy");
        };
        self.execute_cancellable(prepared, cancelled, handoff)
    }
}
