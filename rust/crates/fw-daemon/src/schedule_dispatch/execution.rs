impl ScheduleRoutes {
    fn ensure_work_thread(&self, run: &DueScheduleRun) -> Result<String, String> {
        let threads = self.sessions.thread_store();
        let store = threads.lock().map_err(|_| "work_thread_unavailable")?;
        crate::threads::ensure_scheduled_work_thread(
            &store,
            &run.schedule_id,
            &run.name,
            run.provider.as_deref(),
            run.model.as_deref(),
            chrono::Utc::now(),
        )
        .map_err(|_| "work_thread_unavailable".to_owned())
    }

    fn redirected_delegate_read_only(&self, run: &DueScheduleRun, thread: &str) -> bool {
        let Some(orig) = run
            .target_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty() && *t != thread)
        else {
            return false;
        };
        let ceiling = self
            .sessions
            .thread_store()
            .lock()
            .ok()
            .and_then(|store| store.permission_ceiling(orig).ok())
            .and_then(|raw| crate::runner::PermissionMode::parse(&raw).ok())
            .unwrap_or(crate::runner::PermissionMode::ReadOnly);
        ceiling == crate::runner::PermissionMode::ReadOnly
    }

    fn target_thread(&self, run: &DueScheduleRun) -> Result<String, String> {
        // Scheduled runs never target main-console so they cannot inject into
        // Main Console's timeline or block interactive user prompts.
        if run.routing.route == crate::schedules::RunRoute::WorkThread {
            return self.ensure_work_thread(run);
        }
        let Some(thread) = run
            .target_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            return self.ensure_work_thread(run);
        };
        if crate::threads::is_main_console_id(thread) {
            return self.ensure_work_thread(run);
        }
        if run.legacy_target
            && matches!(
                self.sessions.get_thread(thread),
                Err(ServiceError::NotFound(_))
            )
        {
            return self.ensure_work_thread(run);
        }
        crate::threads::validate_id(thread).map_err(|_| "invalid_target_thread")?;
        Ok(thread.to_owned())
    }

    /// Freeze the actual project rules before choosing a tier or probing a provider.
    pub(crate) fn prepare_compute(
        &self,
        run: &DueScheduleRun,
        req: &mut ResolvedPromptRequest,
    ) -> Result<Vec<String>, String> {
        let thread = self.target_thread(run)?;
        let thread = thread.as_str();
        req.project = self
            .sessions
            .get_thread(thread)
            .map_err(|_| "thread_read_failed")?
            .project_id;
        crate::web_host_routes::normalize_request_project(&mut req.project);
        let assigned = self
            .sessions
            .thread_store()
            .lock()
            .map_err(|_| "threads_unavailable")?
            .project_assignment(req.project.as_deref())?
            .unwrap_or_default();
        req.prompt = scheduled_content(&run.name, &req.prompt);
        match run.execution_mode {
            ExecutionMode::Console => {
                if let Some(exec) = &self.web.prompt_executor {
                    exec.append_project_rules(req.project.as_deref(), &mut req.prompt);
                }
            }
            ExecutionMode::Delegate => self
                .sessions
                .prepare_delegate_prompt(thread, None, None, &mut req.prompt)
                .map_err(|_| "delegate_prompt_unavailable")?,
            ExecutionMode::Direct => unreachable!(),
        }
        Ok(assigned)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is a separate input to one scheduled run"
    )]
    pub(crate) fn dispatch(
        &self,
        run: &DueScheduleRun,
        req: &ResolvedPromptRequest,
        requested_auto: bool,
        is_orchestrator: bool,
        attempts: ComputeAttempts,
        snap: &Snapshot<'_>,
        handoff: &Handoff,
    ) -> Result<String, String> {
        let computed = requested_auto && run.compute.is_some() && req.provider != "auto";
        let thread = self.target_thread(run)?;
        let thread = thread.as_str();
        let prompt = if computed {
            req.prompt.clone()
        } else {
            scheduled_prompt(run, &req.prompt)
        };
        let id = crate::execution_journal::schedule_root(&run.occurrence_id);
        match run.execution_mode {
            ExecutionMode::Console => {
                let limit = server::web_prompt_limit(self.toggles.as_ref())?;
                let _slot = try_acquire_slot(&self.slots, limit)
                    .ok_or(crate::schedules::CONSOLE_BUSY)?;
                let _shared_slot = self
                    .sessions
                    .thread_store()
                    .lock()
                    .map_err(|_| "threads_unavailable")?
                    .try_lock_console_slot(limit)
                    .map_err(|_| "threads_unavailable")?
                    .ok_or(crate::schedules::CONSOLE_BUSY)?;
                // Record the user's text only. The executor receives the classified rule snapshot.
                let raw = if computed {
                    scheduled_prompt(run, &run.prompt)
                } else {
                    prompt.clone()
                };
                let mut body = json!({"thread_id":thread,"prompt":raw,"record_in_thread":true,
                    "prompt_id":id,"rag_auto_inject":true,"ad_hoc":false,"effort":req.effort});
                let mut configured = self.web.clone();
                configured.schedule_orchestrator = is_orchestrator;
                configured.schedule_unattended = !run.routing.read_only;
                configured.schedule_context = run.compute.unwrap_or_default();
                configured.schedule_target_limit = run
                    .target_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(|orig| {
                        crate::web_host_routes::thread_permission_limit(Some(orig), Some(&self.web))
                    });
                let blind_review = run.compute.is_some_and(|c| c.blind_review);
                let ml_auto_fallback =
                    requested_auto && run.use_schedule_provider && req.provider == "auto" && !computed;
                configured.schedule_auto =
                    requested_auto && (!run.use_schedule_provider || ml_auto_fallback) && !computed;
                configured.schedule_pinned_quota_fallback = allow_pinned_console_quota_fallback(
                    computed,
                    requested_auto,
                    run.use_schedule_provider,
                    blind_review,
                );
                if computed {
                    body["provider"] = json!(req.provider);
                    body["model"] = json!(req.model);
                    configured.scheduled_compute = Some(Arc::new(ScheduledConsole {
                        project: req.project.clone(),
                        prompt,
                        attempts,
                    }));
                } else if ml_auto_fallback
                    || (configured.schedule_auto && crate::threads::is_reserved_scheduled_id(thread))
                {
                    // Scheduler-owned threads store history, not a durable provider pin.
                    body["provider"] = json!("auto");
                } else if run.use_schedule_provider {
                    let provider = run.provider.as_deref()
                        .and_then(crate::schedules::explicit_schedule_provider)
                        .ok_or("schedule_provider_required")?;
                    let ml_isolation = self
                        .toggles
                        .as_ref()
                        .and_then(|store| store.load().ok())
                        .is_none_or(|t| t.safety_guardrails.claude_ml_context_isolation);
                    body["provider"] = json!(provider);
                    body["model"] = json!(pinned_console_model(
                        provider,
                        &req.prompt,
                        run.model.as_deref(),
                        req.model.as_deref(),
                        ml_isolation,
                    ));
                }
                let mut response = crate::web_host_routes::respond_api_prompt_with_stores(
                    None,
                    body.to_string().as_bytes(),
                    snap,
                    Some(&configured),
                    self.policy.as_ref(),
                    self.eval.as_ref(),
                    Utc::now(),
                );
                note_handoff(&response, handoff);
                let ml_fallback = should_fallback_ml_auto(
                    computed,
                    run.use_schedule_provider,
                    blind_review,
                    response.status,
                    &response.body,
                );
                if ml_fallback {
                    configured.schedule_auto = true;
                    body["provider"] = json!("auto");
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("model");
                    }
                    response = crate::web_host_routes::respond_api_prompt_with_stores(
                        None,
                        body.to_string().as_bytes(),
                        snap,
                        Some(&configured),
                        self.policy.as_ref(),
                        self.eval.as_ref(),
                        Utc::now(),
                    );
                    note_handoff(&response, handoff);
                }
                if response.status != 200 {
                    if response.status == 409
                        && serde_json::from_slice::<Value>(&response.body)
                            .is_ok_and(|v| v["error"]["code"] == "thread_prompt_already_running")
                    {
                        return Err(crate::schedules::CONSOLE_BUSY.into());
                    }
                    return Err(failure(response));
                }
                let value = serde_json::from_slice::<Value>(&response.body)
                    .map_err(|_| "invalid_console_response")?;
                value["reply"]
                    .as_str()
                    .map(String::from)
                    .ok_or_else(|| "missing_console_reply".into())
            }
            ExecutionMode::Delegate => {
                let exec = attempts.local;
                let redirected_read_only = self.redirected_delegate_read_only(run, thread);
                let selected = std::cell::RefCell::new(None);
                let attempt = |child: &str, provider: &str, model: Option<&str>, effort, exec, providers: &Value| {
                    selected.replace((provider != "auto").then(|| provider.to_owned()));
                    let mut body = json!({"id":child,"parent_thread_id":thread,"prompt":prompt,
                        "provider":provider,"model":model,"text_only": (child != id).then_some(false)});
                    let auto = run.routing.read_only && run.routing.target_node.as_deref() == Some("auto");
                    if run.routing.read_only {
                        body["permission_mode"] = json!("read_only");
                        body["task_kind"] = json!("research");
                        body["text_only"] = json!(false);
                        body["target_node"] = json!(run.routing.target_node);
                    } else if redirected_read_only {
                        body["permission_mode"] = json!("read_only");
                    }
                    self.delegate(
                        child,
                        body,
                        &Snapshot { status: snap.status, providers },
                        BalanceContext {
                            balancer: self.balancer.as_deref().filter(|_| run.routing.target_node.is_some()),
                            telemetry: self.telemetry.as_deref(),
                            authenticated: run.routing.read_only,
                            portable: auto.then_some(crate::toggles::FleetCapability::Schedules),
                            live: self.live.as_ref(),
                            schedule_loopback: exec,
                            schedule_effort: effort,
                            prepared_project: computed.then_some(req.project.as_deref()),
                            scheduled_selection: Some(&selected),
                            scheduled_request_bytes: Some(run.prompt.len()),
                            inherited_auto: (auto || requested_auto) && provider != "auto",
                            ..Default::default()
                        },
                        handoff,
                    )
                };
                let effort = delegate_schedule_effort(
                    computed,
                    requested_auto,
                    &req.provider,
                    req.effort.as_deref(),
                );
                let mut remaining = if requested_auto && !computed {
                    let managed = crate::managed::load(Some(&self.web))
                        .map_err(|_| crate::managed::UNAVAILABLE)?;
                    crate::web_host_routes::schedule_runner::admission::auto_providers(
                        snap, None, false, false, managed.as_ref(),
                    )
                } else {
                    snap.providers.clone()
                };
                let blind_review = run.compute.is_some_and(|c| c.blind_review);
                let mut result = attempt(&id, &req.provider, req.model.as_deref(), effort, exec, &remaining);
                let mut alternatives = attempts.alternatives.iter();
                for index in 1..=crate::web_host_routes::SCHEDULE_TOOL_CAPABLE_PROVIDERS.len() {
                    let Some(rejected) = delegate_retry_provider(
                        &result, selected.take(), requested_auto, blind_review,
                    ) else { break };
                    if !requested_auto && index == 1 {
                        let managed = crate::managed::load(Some(&self.web))
                            .map_err(|_| crate::managed::UNAVAILABLE)?;
                        remaining = delegate_auto_fallback_providers(snap, managed.as_ref(), &rejected);
                    } else {
                        crate::web_host_routes::disable_provider_in_map(&mut remaining, &rejected);
                    }
                    // Classified schedules may only use their admitted routes.
                    let (provider, model, effort) = if computed {
                        let Some(route) = alternatives.next() else { break };
                        (route.provider.as_str(), Some(route.model.as_str()), Some(route.effort))
                    } else {
                        ("auto", None, None)
                    };
                    let child_id = format!("{id}-cloud-{index}");
                    let next = attempt(&child_id, provider, model, effort, None, &remaining);
                    if matches!(&next, Err(reason) if reason.contains("no_eligible_provider")
                        || reason.contains("no_tool_capable_provider"))
                    {
                        break;
                    }
                    result = next;
                }
                delegate_outcome(result?)
            }
            ExecutionMode::Direct => unreachable!("direct CLI is handled before console routing"),
        }
    }

    fn delegate(
        &self,
        id: &str,
        body: Value,
        snap: &Snapshot<'_>,
        balance: BalanceContext<'_>,
        handoff: &Handoff,
    ) -> Result<CompletionEvent, String> {
        // Register before placement because a runner may complete synchronously.
        let (tx, rx) = mpsc::channel();
        self.completions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned(), tx);
        let placement = portable::place(
            &body,
            &self.sessions,
            snap,
            self.toggles.as_ref(),
            self.policy.as_ref(),
            balance,
            Utc::now(),
        );
        if placement.is_ok() {
            handoff.mark();
        }
        let result = match placement {
            // A peer-reported failure is post-launch, even if its summary resembles a local quota error.
            Ok((_, Some(event))) if !event.state.has_reply() => Err("peer worker failed".into()),
            Ok((_, Some(event))) => Ok(event),
            Ok((_, None)) => {
                match rx.recv_timeout(crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT) {
                    Ok(event) => Ok(event),
                    Err(_) => {
                        let _ = self.sessions.cancel_delegate(
                            id,
                            Some("scheduled run timeout".into()),
                            Utc::now(),
                        );
                        Err(format!("delegate {id} completion timeout"))
                    }
                }
            }
            // A missing executable emits a failure synchronously before placement returns.
            // Generic runner errors may follow a launch and must never be replayed.
            Err(response) => match rx.try_recv() {
                Ok(event) if event.summary.as_deref() == Some("cli_not_found") => Ok(event),
                _ => {
                    note_handoff(&response, handoff);
                    Err(failure(response))
                }
            },
        };
        self.completions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        result
    }
}

/// Any answer that does not prove a refusal may have followed a launch.
fn note_handoff(response: &Response, handoff: &Handoff) {
    if !refused_before_launch(response.status, &response.body) {
        handoff.mark();
    }
}

/// Exact refusals that the prompt and delegate routes send before any launch.
/// A CLI exit or an earlier attempt means that a provider was already started.
fn refused_before_launch(status: u16, body: &[u8]) -> bool {
    let Ok(body) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let error = &body["error"];
    let refused = matches!(
        (status, error["code"].as_str().unwrap_or_default()),
        (
            400 | 409,
            "ml_provider_excluded" | "claude_ml_context_excluded"
        ) | (403, "project_provider_not_assigned")
            | (409, "thread_prompt_already_running")
            | (
                503,
                "quota_exhausted"
                    | "hard_cap"
                    | "provider_pacing_denied"
                    | "no_eligible_provider"
                    | "no_tool_capable_provider"
                    | "project_provider_unavailable"
                    | "delegate_provider_unavailable"
            )
    );
    refused
        && body.get("attempts").is_none()
        && crate::web_host_routes::CliExit::from_error(error).is_none()
}

fn pinned_console_model<'a>(
    provider: &str,
    prompt: &str,
    run_model: Option<&'a str>,
    req_model: Option<&'a str>,
    ml_isolation: bool,
) -> Option<&'a str> {
    if ml_isolation
        && crate::runner::targets::ml_work(prompt, &[])
        && let Some(promoted) = req_model
        && crate::runner::targets::ml_target(provider, promoted)
    {
        return Some(promoted);
    }
    run_model
}

fn should_fallback_ml_auto(
    computed: bool,
    use_schedule_provider: bool,
    blind_review: bool,
    status: u16,
    body: &[u8],
) -> bool {
    !computed
        && status == 409
        && use_schedule_provider
        && !blind_review
        && serde_json::from_slice::<Value>(body).is_ok_and(|v| {
            matches!(
                v["error"]["code"].as_str(),
                Some("ml_provider_excluded" | "claude_ml_context_excluded")
            )
        })
}

fn delegate_retry_provider(
    result: &Result<CompletionEvent, String>,
    selected: Option<String>,
    requested_auto: bool,
    blind_review: bool,
) -> Option<String> {
    if blind_review {
        return None;
    }
    match result {
        Err(err) if is_prelaunch_delegate_quota_exhausted(err) => selected,
        Ok(event) if requested_auto && event.state == crate::threads::DelegateState::Failed
            && event.summary.as_deref().is_some_and(delegate_can_fail_over) =>
        {
            Some(event.provider.clone())
        }
        _ => None,
    }
}

fn is_prelaunch_delegate_quota_exhausted(err: &str) -> bool {
    matches!(
        err,
        "schedule dispatch HTTP 503: quota_exhausted"
            | "schedule dispatch HTTP 503: hard_cap"
            | "schedule dispatch HTTP 503: provider_pacing_denied"
    )
}

fn delegate_auto_fallback_providers(
    snap: &Snapshot<'_>,
    managed: Option<&fw_core::managed_policy::ManagedPolicy>,
    pinned_provider: &str,
) -> Value {
    let mut remaining = crate::web_host_routes::schedule_runner::admission::auto_providers(
        snap, None, false, false, managed,
    );
    crate::web_host_routes::disable_provider_in_map(&mut remaining, pinned_provider);
    remaining
}

fn delegate_schedule_effort(
    computed: bool,
    requested_auto: bool,
    provider: &str,
    effort: Option<&str>,
) -> Option<crate::dispatch_eval::EffortLevel> {
    effort
        .filter(|_| computed || (!requested_auto && provider != "auto"))
        .map(str::trim)
        .and_then(crate::dispatch_eval::EffortLevel::parse)
}

fn allow_pinned_console_quota_fallback(
    computed: bool,
    requested_auto: bool,
    use_schedule_provider: bool,
    blind_review: bool,
) -> bool {
    !computed && !requested_auto && use_schedule_provider && !blind_review
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    #[test]
    fn only_an_exact_refusal_proves_that_nothing_was_launched() {
        let refused =
            |status, body: Value| refused_before_launch(status, body.to_string().as_bytes());
        let coded = |code: &str| json!({"error": {"code": code}});
        for (status, code) in [
            (400, "claude_ml_context_excluded"),
            (409, "ml_provider_excluded"),
            (403, "project_provider_not_assigned"),
            (409, "thread_prompt_already_running"),
            (503, "quota_exhausted"),
            (503, "hard_cap"),
            (503, "no_eligible_provider"),
            (503, "delegate_provider_unavailable"),
        ] {
            assert!(refused(status, coded(code)), "{status} {code}");
            assert!(
                !refused(502, coded(code)),
                "{code} from a backend is ambiguous"
            );
            let mut tried = coded(code);
            tried["attempts"] = json!([{"provider": "codex"}]);
            assert!(
                !refused(status, tried),
                "{code} after an attempt is ambiguous"
            );
        }
        assert!(!refused(502, coded("prompt_backend_error")));
        assert!(!refused(504, coded("prompt_timeout")));
        assert!(!refused(503, coded("something_new")));
        assert!(!refused_before_launch(503, b"not json"));
    }
}
