//! Execute the selected provider and enforce admission constraints on fallback.

use super::*;

use fw_core::managed_policy::ManagedPolicy;

pub(super) struct Dispatch<'a> {
    pub recording: bool,
    pub touched_paths: &'a [String],
    pub explicit: Option<AutoRoutePolicy>,
    pub executor: &'a dyn PromptExecutor,
    pub snap: &'a Snapshot<'a>,
    pub managed: Option<&'a ManagedPolicy>,
    pub assignment: Option<&'a [String]>,
    pub toggle_state: Option<ToggleState>,
    pub toggle_unavailable: bool,
    pub orchestrator: bool,
    pub has_image: bool,
    pub local_auto_fallback: bool,
    pub requested_model: Option<String>,
    pub cloud_risk: RiskLevel,
    pub configured_rule: Option<AutoRoutingRule>,
}

pub(super) struct Outcome {
    pub result: Result<PromptExecutionOutput, PromptError>,
    pub attempts: Vec<PromptAttemptRecord>,
    pub started: Instant,
}

pub(super) fn explicit_policy(
    auto: Option<&AutoRoutePolicy>,
    config: Option<&WebHostConfig>,
    toggles: Option<&ToggleState>,
    mut task: DispatchEvalRequest,
    raw_prompt: &str,
    resolved: &ResolvedPromptRequest,
) -> Result<Option<AutoRoutePolicy>, Response> {
    if auto.is_some() || config.is_some_and(|cfg| cfg.schedule_auto) {
        return Ok(None);
    }
    let mut policy = AutoRoutePolicy::default();
    policy.sync_ml_isolation(toggles);
    task.inspect_prompt(raw_prompt);
    policy.task = Some(task);
    check_explicit(&mut policy, resolved)?;
    Ok(Some(policy))
}

/// Check both the initial context and the final outbound request before any thread write.
pub(super) fn check_explicit(
    policy: &mut AutoRoutePolicy,
    resolved: &ResolvedPromptRequest,
) -> Result<(), Response> {
    resolved.inspect_outbound(policy);
    if policy.excludes_ml_endpoint(&resolved.provider) {
        return Err(error(409, "claude_ml_context_excluded"));
    }
    if policy.task.as_ref().is_some_and(DispatchEvalRequest::has_ml_context)
        && !crate::runner::targets::ml_target(&resolved.provider, resolved.model.as_deref().unwrap_or_default())
    {
        return Err(error(409, "ml_provider_excluded"));
    }
    Ok(())
}

pub(super) enum PromptRoute<'a> {
    Worker(Value),
    ReadOnlyConsole(Option<&'a ToggleState>),
    Refused,
}

/// None authorizes normal inline dispatch, which has no read-only contract.
/// A restored pin is just as binding as an explicit one. Never erase either
/// to qualify for Auto, or fall through when the worker is unavailable.
pub(super) fn automatic_delegate<'a>(
    req: &PromptRequest,
    options: &PromptOptions,
    is_auto: bool,
    state: Option<&'a ToggleState>,
    services: PromptServices<'_>,
    turn: &PromptTurn<'_>,
) -> Option<PromptRoute<'a>> {
    if let Some(input) = worker_input(req, options, is_auto, state, services, turn) {
        return Some(PromptRoute::Worker(input));
    }
    if req.read_only != Some(true) {
        return None;
    }
    if options.thread_id.is_none() && is_auto && req.core_id.is_none()
        && req.attachments.is_empty() && req.permission_mode.is_none()
        && req.task_packet.is_none() && services.config.is_some_and(|cfg| !cfg.scheduled_turn)
    {
        return Some(PromptRoute::ReadOnlyConsole(state));
    }
    Some(PromptRoute::Refused)
}

fn worker_input(
    req: &PromptRequest,
    options: &PromptOptions,
    is_auto: bool,
    state: Option<&ToggleState>,
    services: PromptServices<'_>,
    turn: &PromptTurn<'_>,
) -> Option<Value> {
    let state = state?;
    let settings = state.auto_delegation.as_ref()?;
    let parent = options.thread_id.as_deref()?;
    let host = turn.delegation.as_ref()?;
    if !settings.enabled
        || (!settings.always_delegate && req.target_node.is_none())
        || !is_auto
        || options.delegate_mode == Some("off")
        || services.config?.scheduled_turn
        || req
            .effort
            .as_deref()
            .is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto"))
        || req.core_id.is_some()
        || !req.attachments.is_empty()
        || req.permission_mode.is_some()
        || req
            .model
            .as_deref()
            .is_some_and(|m| !m.is_empty() && m != "auto")
        || req
            .resolved_model
            .as_deref()
            .is_some_and(|m| !m.is_empty() && m != "auto")
    {
        return None;
    }
    let store = services.auto_policy?;
    let policy = store.load().ok()?;
    // Read-only turns need the isolated text-only worker even at PR capacity.
    // Normal chats fall back inline at either cap. All launches still go through admission.
    if policy.auto_delegate_mode == crate::auto_policy::AutoDelegateMode::Off
        || (req.read_only != Some(true) && host.at_pr_limit(&policy, state, services.now))
    {
        return None;
    }
    // Placement checks the whole outbound packet. If only older conversation
    // triggers a guard, keep this chat inline instead of asking to delegate it.
    // Never strip history or weaken a worker's launch checks.
    if req.read_only != Some(true) && req.task_packet.is_none() && req.touched_paths.is_empty()
        && let Some(history) = req.history.as_ref()
    {
        let protected = |text: &str| {
            policy.classify_prompt(text, &[]).risk_level == crate::auto_policy::RiskLevel::High
                || store.frozen_security_flags().requires_confirmation(text, &[]).unwrap_or(true)
        };
        if !protected(&req.prompt) && history.iter()
            .filter_map(|item| item["content"].as_str()).any(protected)
        {
            return None;
        }
    }
    Some(json!({
        "id":turn.delegate_id, "parent_thread_id":parent, "provider":"auto", "touched_paths":req.touched_paths,
        "touches_ml":req.touches_ml, "prompt_context":req.prompt_context, "task_packet":req.task_packet,
        "permission_mode":if req.read_only == Some(true) { "read_only" } else { "supervised" },
        "target_node":req.target_node,
        "task_kind":req.target_node.as_ref().map(|_| "research"),
        "text_only":req.read_only == Some(true) && req.target_node.is_none(),
    }))
}

#[allow(clippy::too_many_arguments)]
// An unthreaded Auto console has no parent for a worker. Use the existing
// loopback admission and preparation, but never retry on a tool-capable CLI.
fn read_only_console<'a>(
    mut req: PromptRequest,
    options: &PromptOptions,
    admission: &prompt_thread_admission::ThreadAdmission<'_>,
    config: Option<&'a WebHostConfig>,
    services: PromptServices<'_>,
    snap: &Snapshot<'_>,
    turn: &mut PromptTurn<'a>,
    state: Option<&ToggleState>,
) -> Result<PromptExecution, Response> {
    let denied = || error(409, "read_only_unavailable");
    let cfg = config.ok_or_else(denied)?;
    if cfg.schedule_auto || admission.assignment.as_ref().is_some_and(|ids| !ids.is_empty())
        || (cfg.task_routing_toggles.is_some() && state.is_none())
    {
        return Err(denied());
    }
    let executor = cfg.prompt_executor.as_deref()
        .filter(|exec| exec.supports_local_auto_fallback()).ok_or_else(denied)?;
    let managed = crate::managed::load(config).map_err(|_| error(503, crate::managed::UNAVAILABLE))?;
    let context = prompt_context::apply_context(&mut req, config)?;
    let selection = select_provider(&req, model_preferences(&req)?, services, ProviderContext {
        snap, managed: managed.as_ref(), toggle_state: state, raw_provider: Some("auto"),
        executor: Some(executor), has_harness: false, has_image: false,
        local_auto_fallback: true, orchestrator: false,
    })?;
    let mut policy = selection.auto_route_policy.ok_or_else(denied)?;
    if selection.target.provider != "auto" || policy.is_high_risk || selection.target.effort.is_some()
        || selection.requested_model != selection.target.resolved_model
    {
        return Err(denied());
    }
    // No cloud tier or task-rule fallback may run after a failed loopback.
    policy.allowed_providers.retain(|p| is_local_provider(p) || p == COLAB_PROVIDER);
    let touched_paths = req.touched_paths.clone();
    let (mut resolved, mut augmentation) = prepare_prompt(
        req, services, &context.raw_prompt, (context.core.len() > 0).then_some(context.original_len),
        options, Some(&policy), state, selection.target, context.history_messages,
    )?;
    let user_message = prompt_recording::record_prompt(
        admission, None, &context.raw_prompt, &mut resolved, context.core, false, false, config,
        services.now, None, turn, None, None,
    )?;
    if resolved.provider != "auto" || !resolved.attachments.is_empty() {
        return Err(denied());
    }
    let outcome = dispatch(Dispatch {
        recording: false, touched_paths: &touched_paths, explicit: None, executor, snap, managed: managed.as_ref(),
        assignment: None, toggle_state: state.cloned(), toggle_unavailable: false,
        orchestrator: false, has_image: false, local_auto_fallback: true,
        requested_model: selection.requested_model, cloud_risk: selection.cloud_risk,
        configured_rule: None,
    }, &mut resolved, Some(&policy), services, turn, &mut augmentation)?;
    Ok(PromptExecution {
        result: outcome.result, attempts: outcome.attempts, resolved,
        augmentation: Some(augmentation), auto_route_policy: Some(policy),
        started: outcome.started, evidence: false, has_image: false, user_message,
    })
}

pub(super) fn receipt(worker: &crate::threads::DelegateRun) -> String {
    format!(
        "Delegated to {} ({}). Track run {} in Workers.",
        worker.provider, worker.model, worker.id
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn delegate_turn<'a>(
    route: PromptRoute<'_>,
    req: PromptRequest,
    options: &PromptOptions,
    admission: &prompt_thread_admission::ThreadAdmission<'_>,
    config: Option<&'a WebHostConfig>,
    services: PromptServices<'_>,
    snap: &Snapshot<'_>,
    turn: &mut PromptTurn<'a>,
) -> Response {
    let mut input = match route {
        PromptRoute::Worker(input) => input,
        PromptRoute::Refused => return error(409, "read_only_unavailable"),
        PromptRoute::ReadOnlyConsole(state) => {
            return match read_only_console(req, options, admission, config, services, snap, turn, state) {
                Ok(execution) => execution_response(execution, options, services, snap, None, None, turn),
                Err(response) => response,
            };
        }
    };
    let now = services.now;
    let history = match validate_and_extract_prompt_history(req.history) {
        Ok(messages) => messages,
        Err((status, code)) => return error(status, code),
    };
    let mut resolved = ResolvedPromptRequest {
        prompt: req.prompt.clone(),
        provider: req.provider.unwrap_or_else(|| "auto".into()),
        model: req.model,
        project: req.project,
        history,
        attachments: vec![],
        prompt_id: options.prompt_id.clone(),
        effort: None,
        permission_mode: None,
        agy_mode: Default::default(),
    };
    let mut worker_restore = None;
    let user_message = match prompt_recording::record_prompt(
        admission,
        options.thread_id.as_deref(),
        &req.prompt,
        &mut resolved,
        Default::default(),
        false,
        false,
        config,
        now,
        None,
        turn,
        None,
        Some(&mut worker_restore),
    ) {
        Ok(message) => message,
        Err(response) => return response,
    };
    if thread_prompt_interrupted() {
        return error(409, "prompt_interrupted");
    }
    // Placement owns prompt preparation. Never consume queued steers or wakes for a raw packet.
    input["prompt"] = Value::String(req.prompt);
    let Some(host) = &turn.delegation else {
        return error(503, "sessions_unavailable");
    };
    if let Some(Err(response)) = turn.durable.as_mut().map(durable_turn::Running::launch) {
        return response;
    }
    // Register the child before launch when its id is known. A completion that
    // lands before registration is recorded as a delivery and applied then.
    let parent = input["parent_thread_id"].as_str().map(str::to_owned);
    let known_child = input["id"].as_str().filter(|_| req.target_node.is_none()).map(str::to_owned);
    if let (Some(running), Some(parent), Some(child)) = (turn.durable.as_ref(), &parent, &known_child)
        && let Err(err) = running.register_child(parent, child)
    {
        return err.response();
    }
    let started = Instant::now();
    let (worker, remote) = match host.launch(
        input,
        &resolved.history,
        worker_restore.as_ref(),
        turn.prompt_fingerprint.as_deref(),
        snap,
        config.and_then(|c| c.task_routing_toggles.as_ref()),
        services.auto_policy,
        now,
    ) {
        Ok(worker) => worker,
        Err(response) => return response,
    };
    if remote.is_none() && known_child.is_none()
        && let (Some(running), Some(parent)) = (turn.durable.as_ref(), &parent)
        && let Err(err) = running.register_child(parent, &worker.id)
    {
        // The child is already running; settlement then shows no wait for it.
        eprintln!("[orbis] dependency registration failed for {}: {err:?}", worker.id);
    }
    turn.dispatched = true;
    let reply = if let Some(event) = remote {
        if !event.state.has_reply() {
            return error(502, "peer_worker_failed");
        }
        event.summary.unwrap_or_else(|| format!("Remote worker {} finished.", worker.id))
    } else {
        turn.worker = Some(worker.id.clone());
        turn.handoff_memory();
        receipt(&worker)
    };
    if let Some((cfg, id)) = config.zip(options.prompt_id.as_deref()) {
        cfg.prompt_trace_store.push_event(
            id,
            PromptTraceEvent::new(
                "done",
                "Delegated",
                &reply,
                "ok",
                elapsed_millis_u64(started),
            ),
        );
    }
    let execution = PromptExecution {
        result: Ok(PromptExecutionOutput {
            reply,
            provider: worker.provider,
            model: worker.model,
            latency_ms: None,
        }),
        attempts: vec![],
        resolved,
        augmentation: None,
        auto_route_policy: None,
        started,
        evidence: false,
        has_image: false,
        user_message,
    };
    execution_response(
        execution,
        options,
        services,
        snap,
        admission.recording,
        None,
        turn,
    )
}

pub(super) fn dispatch(
    dispatch: Dispatch<'_>,
    resolved: &mut ResolvedPromptRequest,
    auto_route_policy: Option<&AutoRoutePolicy>,
    services: PromptServices<'_>,
    turn: &mut PromptTurn<'_>,
    augmentation: &mut prompt_preparation::PromptAugmentation,
) -> Result<Outcome, Response> {
    let PromptServices { config, now, .. } = services;
    let Dispatch {
        recording, touched_paths,
        explicit,
        executor,
        snap,
        managed,
        assignment,
        toggle_state,
        toggle_unavailable,
        orchestrator,
        has_image,
        local_auto_fallback,
        requested_model,
        cloud_risk,
        configured_rule,
    } = dispatch;
    let trace_store = config.map(|cfg| cfg.prompt_trace_store.as_ref());
    // A targeted chat or project can resolve Auto to a concrete first choice.
    // Keep the fallback chain inside this turn so recording stays single-shot.
    let scheduled_auto = config.is_some_and(|cfg| cfg.schedule_auto);
    let inherited = (scheduled_auto && auto_route_policy.is_none()).then(|| {
        let mut policy = AutoRoutePolicy::from_stores(
            services.auto_policy,
            services.provider_eval,
            &resolved.prompt,
            touched_paths,
            now,
        );
        policy.sync_ml_isolation(toggle_state.as_ref());
        policy.managed = managed.cloned();
        policy
    });
    let explicit = explicit.unwrap_or_default();
    if let Some(running) = turn.durable.as_mut() {
        running.launch()?;
    }
    let started = Instant::now();
    let prompt_id = resolved.prompt_id.clone();
    let _live = cli_prompt_runner::live::Scope::enter(
        config.filter(|cfg| !cfg.scheduled_turn),
        turn.active.as_ref().map(|active| active.id.clone()),
        prompt_id.clone(),
    );
    let restore = turn.active.as_ref().filter(|_| recording).and_then(|active| Some(auto_fallback::RestoreSource {
        store: config?.prompt_threads.clone()?,
        id: active.id.clone(),
        provider: resolved.provider.clone(),
    }));
    let mut handoff = || {
        if !turn.dispatched {
            turn.dispatched = true;
            if let Some(sha) = turn.deferred_restore.take()
                && let Some(source) = &restore
            {
                crate::http::confirm_restore(&source.store, &source.id, &sha, now);
            }
            turn.handoff_memory();
            augmentation.handoff(config, prompt_id.as_deref());
        }
    };
    let (exec_result, exec_attempts): (
        Result<PromptExecutionOutput, PromptError>,
        Vec<PromptAttemptRecord>,
    ) = if let Some(policy) = auto_route_policy.or(inherited.as_ref()) {
        let fallback_ctx = AutoFallbackContext {
            restore: restore.clone(),
            status: snap.status.clone(),
            providers: snap.providers.clone(),
            scheduled_auto,
            policy: policy.clone(),
            cloud_risk: if policy.is_high_risk {
                RiskLevel::High
            } else {
                cloud_risk
            },
            has_image,
            local_auto_fallback: local_auto_fallback && !scheduled_auto,
            requested_model: if scheduled_auto {
                None
            } else {
                requested_model
            },
            task_rule: configured_rule,
            toggles: toggle_state,
            now,
        };
        match auto_fallback::dispatch_auto(executor, resolved, trace_store, fallback_ctx, &mut handoff)
        {
            Ok(success) => (Ok(success.output), success.attempts),
            Err(failure) => {
                if failure.no_eligible_provider && !thread_prompt_interrupted() {
                    return Err(prompt_execution_response::with_attempts(
                        error(503, "no_eligible_provider"), &failure.attempts,
                    ));
                }
                (Err(failure.error), failure.attempts)
            }
        }
    } else if thread_prompt_interrupted() {
        (
            Err(PromptError::InvalidInput("prompt_interrupted".into())),
            Vec::new(),
        )
    } else if let Some(compute) = config.and_then(|cfg| cfg.scheduled_compute.as_ref()) {
        return Ok(dispatch_classified(
            executor,
            resolved,
            trace_store,
            &compute.attempts,
            &mut handoff,
            |name, model| {
                (!explicit.task.as_ref().is_some_and(DispatchEvalRequest::has_ml_context)
                    || crate::runner::targets::ml_target(name, model))
                    && !explicit.excludes_ml_endpoint(name)
                    && schedule_runner::admission::scheduled_allowed(name, managed)
                    && !toggle_unavailable
                    && (orchestrator
                        || !endpoint_is_held(
                            snap.status,
                            snap.providers,
                            toggle_state.as_ref(),
                            name,
                        ))
                    && assignment
                        .is_none_or(|ids| crate::threads::project_assignment::permits(ids, name))
            },
        ));
    } else {
        let first = executor.execute_with_handoff(resolved, trace_store, None, &mut handoff);
        if config.is_some_and(|cfg| cfg.schedule_pinned_quota_fallback)
            && let Err(PromptError::QuotaExhausted(ref raw)) = first
            && CliExit::parse(raw).is_none()
            && !thread_prompt_interrupted()
        {
            eprintln!(
                "[prompt_dispatch] pinned scheduled console provider '{}' returned quota_exhausted; falling back to auto in-turn",
                resolved.provider
            );
            let mut fallback_providers = schedule_runner::admission::auto_providers(
                snap,
                assignment,
                orchestrator,
                toggle_unavailable,
                managed,
            );
            disable_provider_in_map(&mut fallback_providers, &resolved.provider);
            let mut policy = AutoRoutePolicy::from_stores(
                services.auto_policy,
                services.provider_eval,
                &resolved.prompt,
                touched_paths,
                now,
            );
            policy.sync_ml_isolation(toggle_state.as_ref());
            policy.managed = managed.cloned();
            let effective_risk = if policy.is_high_risk {
                RiskLevel::High
            } else {
                cloud_risk
            };
            if let Ok((next_provider, next_model)) = select_cloud_candidate(
                snap.status,
                &fallback_providers,
                effective_risk,
                Some(&policy),
                toggle_state.as_ref(),
                true,
                now,
            ) {
                resolved.provider = next_provider;
                resolved.model = next_model;
                let fallback_ctx = AutoFallbackContext {
                    restore: restore.clone(),
                    status: snap.status.clone(),
                    providers: fallback_providers,
                    scheduled_auto: true,
                    policy,
                    cloud_risk: effective_risk,
                    has_image,
                    local_auto_fallback: false,
                    requested_model: None,
                    task_rule: configured_rule,
                    toggles: toggle_state,
                    now,
                };
                match auto_fallback::dispatch_auto(
                    executor,
                    resolved,
                    trace_store,
                    fallback_ctx,
                    &mut handoff,
                ) {
                    Ok(success) => (Ok(success.output), success.attempts),
                    Err(failure) => {
                        if failure.no_eligible_provider && !thread_prompt_interrupted() {
                            (first, Vec::new())
                        } else {
                            (Err(failure.error), failure.attempts)
                        }
                    }
                }
            } else {
                (first, Vec::new())
            }
        } else {
            (first, Vec::new())
        }
    };
    Ok(Outcome {
        result: exec_result,
        attempts: exec_attempts,
        started,
    })
}

// A classified turn uses its own ordered alternatives, but like ordinary Auto
// the turn owns the one terminal event, even when an executor emits its own.
fn dispatch_classified(
    executor: &dyn PromptExecutor,
    resolved: &mut ResolvedPromptRequest,
    store: Option<&PromptTraceStore>,
    plan: &crate::http::schedule_dispatch::ComputeAttempts,
    handoff: &mut dyn FnMut(),
    allowed: impl Fn(&str, &str) -> bool,
) -> Outcome {
    let started = Instant::now();
    let trace = store.zip(resolved.prompt_id.as_deref());
    if let Some((store, id)) = trace {
        store.defer_terminal(id, true);
    }
    let mut attempts = Vec::new();
    let mut alternatives = plan.alternatives.iter();
    let mut local = plan.local.as_ref();
    let result = loop {
        let start = Instant::now();
        let result = match local.take() {
            Some(exec) => exec.execute_loopback_with_handoff(
                resolved,
                None,
                None,
                store,
                &thread_prompt_interrupted,
                handoff,
            ),
            None => executor.execute_with_handoff(resolved, store, None, handoff),
        }
        .and_then(|out| {
            if out.reply.trim().is_empty() {
                Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
            } else if is_forbidden_model(&out.model) {
                Err(PromptError::ForbiddenModel("forbidden model".into()))
            } else {
                Ok(out)
            }
        });
        let record = PromptAttemptRecord {
            attempt: attempts.len() + 1,
            provider: result
                .as_ref()
                .map_or(&resolved.provider, |out| &out.provider)
                .clone(),
            model: result
                .as_ref()
                .map_or_else(|_| resolved.model.clone(), |out| Some(out.model.clone())),
            status: if result.is_ok() { "ok" } else { "failed" },
            failure_reason: result.as_ref().err().map(retry_trace_detail),
            elapsed_ms: elapsed_millis_u64(start),
        };
        if let Some((store, id)) = trace {
            store.record_attempt(id, record.clone());
        }
        attempts.push(record);
        if thread_prompt_interrupted() {
            break Err(PromptError::InvalidInput("prompt_interrupted".into()));
        }
        if !result.as_ref().is_err_and(schedule_can_fail_over) {
            break result;
        }
        let Some(route) = alternatives.find(|r| allowed(r.provider.as_str(), &r.model)) else {
            break result;
        };
        resolved.provider = route.provider.as_str().into();
        resolved.model = Some(route.model.clone());
        resolved.effort = Some(route.effort.as_str().into());
    };
    if let Some((store, id)) = trace {
        store.defer_terminal(id, false);
        let interrupted = matches!(
            &result,
            Err(PromptError::InvalidInput(msg)) if msg == "prompt_interrupted"
        );
        if !interrupted {
            let ms = elapsed_millis_u64(started);
            let event = match &result {
                Ok(out) => PromptTraceEvent::new("done", "Done", &out.reply, "ok", ms),
                Err(err) => {
                    PromptTraceEvent::new("error", "Error", &retry_trace_detail(err), "error", ms)
                }
            };
            store.push_event(id, event);
        }
    }
    Outcome {
        result,
        attempts,
        started,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch_eval::{EffortLevel, FallbackRoute};
    use crate::http::schedule_dispatch::ComputeAttempts;

    struct FailedFirst(bool);

    impl PromptExecutor for FailedFirst {
        fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
            unreachable!()
        }

        fn execute_with_trace(
            &self,
            req: &ResolvedPromptRequest,
            store: Option<&PromptTraceStore>,
        ) -> Result<PromptExecutionOutput, PromptError> {
            let store = store.unwrap();
            let id = req.prompt_id.as_deref().unwrap();
            if req.provider == "codex" {
                let snapshot = store.snapshot(id, None);
                assert!(!snapshot.done);
                assert_eq!(snapshot.attempts.len(), 1);
                assert_eq!(snapshot.attempts[0].provider, "agy");
                assert_eq!(snapshot.attempts[0].status, "failed");
                if self.0 {
                    store.push_event(id, PromptTraceEvent::new("done", "Done", "ok", "ok", 1));
                    return Ok(PromptExecutionOutput {
                        provider: req.provider.clone(),
                        model: req.model.clone().unwrap(),
                        reply: "ok".into(),
                        latency_ms: None,
                    });
                }
            }
            store.push_event(id, PromptTraceEvent::new("error", "Failed", "", "error", 1));
            Err(PromptError::Unavailable("cli_spawn_failed: private details".into()))
        }
    }

    #[test]
    fn classified_retry_records_each_attempt_and_emits_one_terminal_event() {
        let plan = ComputeAttempts {
            local: None,
            alternatives: vec![FallbackRoute {
                provider: ProviderKind::Codex,
                model: "gpt-6.3-astra".into(),
                effort: EffortLevel::Medium,
            }],
        };
        for success in [true, false] {
            let store = PromptTraceStore::new();
            let mut req = ResolvedPromptRequest {
                prompt_id: Some("classified".into()),
                prompt: "test".into(),
                provider: "agy".into(),
                model: Some("gemini-4-neon".into()),
                effort: None,
                project: None,
                attachments: vec![],
                history: vec![],
                permission_mode: None,
                agy_mode: Default::default(),
            };
            let outcome = dispatch_classified(
                &FailedFirst(success),
                &mut req,
                Some(&store),
                &plan,
                &mut || {},
                |_, _| true,
            );
            assert_eq!(outcome.result.is_ok(), success);
            let trace = store.snapshot("classified", None);
            assert!(trace.done);
            assert_eq!(trace.attempts, outcome.attempts);
            assert_eq!(trace.attempts.len(), 2);
            assert_eq!(trace.attempts[1].provider, "codex");
            assert_eq!(trace.attempts[1].attempt, 2);
            assert!(
                !serde_json::to_string(&trace)
                    .unwrap()
                    .contains("private details")
            );
            let terminals: Vec<_> = trace
                .events
                .iter()
                .map(|e| e.kind.as_str())
                .filter(|k| matches!(*k, "done" | "error"))
                .collect();
            assert_eq!(terminals, [if success { "done" } else { "error" }]);
        }
    }
}
