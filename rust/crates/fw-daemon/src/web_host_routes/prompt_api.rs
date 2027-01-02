//! `/v1/prompt` request orchestration: validate, admit the thread, select a
//! provider, prepare and record the prompt, dispatch it, and build the response.
//! The steps live in the sibling `prompt_*` modules; this module sequences them.

use super::*;
use super::prompt_provider_selection::task_target;

/// What one `/v1/prompt` request holds while it runs: the thread's prompt slot
/// and, for `log_in_thread` sends, the turn being saved in that thread.
#[derive(Default)]
pub(super) struct PromptTurn<'a> {
    /// Only the lock-holding drainer may supply a batch, never a prompt request.
    pub(super) account_watch: Option<&'a [crate::wake_inbox::InboxEvent]>,
    pub(super) interactive_pin: bool,
    pub(super) durable: Option<durable_turn::Running>,
    pub(super) payload_sha256: Option<String>,
    pub(super) asynchronous: bool,
    /// Context window the recorded history was sized for, when one target is known.
    pub(super) history_window: Option<u64>,
    pub(super) recorded_window: Option<loopback_text::RecordedWindow>,
    pub(super) delegation: Option<crate::http::PromptDelegation<'a>>,
    pub(super) unthreaded: Option<UnthreadedPrompt<'a>>,
    pub(super) restore_reservation: Option<crate::storage::FileLock>,
    pub(super) active: Option<ActiveThreadPrompt<'a>>,
    pub(super) log: Option<passive_thread_log::PassiveThreadLog<'a>>,
    pub(super) receipt: Option<crate::execution_journal::Ticket>,
    pub(super) replay_claim: Option<crate::idempotency_receipts::Claim>,
    pub(super) delegate_id: Option<String>,
    /// Thread this request creates, when it carries `create_thread`.
    pub(super) new_thread: Option<String>,
    /// That thread, once this request stored it. A refusal before the prompt is
    /// recorded deletes it again.
    pub(super) created_thread: Option<prompt_new_thread::CreatedThread>,
    pub(super) prompt_fingerprint: Option<String>,
    pub(super) deferred_restore: Option<String>,
    pub(super) defer_cloud_window: bool,
    pub(super) dispatched: bool,
    pub(super) mutated: bool,
    pub(super) preference: Option<crate::project_memory::routine::Capture>,
    pub(super) worker: Option<String>,
    pub(super) steer_carry_over: Option<(Arc<PromptSteerQueue>, String, String)>,
    pub(super) pending_wakes: Option<PendingWakeConsumption>,
    /// The caller asked how its message was delivered.
    pub(super) report_delivery: bool,
}

#[derive(Clone, Copy)]
pub(super) struct PromptServices<'a> {
    pub(super) config: Option<&'a WebHostConfig>,
    pub(super) auto_policy: Option<&'a AutoPolicyStore>,
    pub(super) provider_eval: Option<&'a ProviderEvalStore>,
    pub(super) now: DateTime<Utc>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "held prompts and the public entry points pass each store separately"
)]
pub(super) fn respond_api_prompt_inner<'a>(
    query: Option<&str>,
    body: &[u8],
    snap: &Snapshot<'_>,
    config: Option<&'a WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    ad_hoc_store: Option<&crate::ad_hoc::AdHocStore>,
    feature_requests: Option<&crate::feature_requests::FeatureRequestStore>,
    now: DateTime<Utc>,
    recovery: Option<&HeldPrompt>, prompt_lock: Option<crate::storage::FileLock>,
    turn: &mut PromptTurn<'a>,
) -> Response {
    let services = PromptServices { config, auto_policy, provider_eval, now };
    let ValidatedPrompt { mut req, options } = match validate_prompt(
        query, body, snap, services, ad_hoc_store, feature_requests, recovery, turn,
    ) {
        std::ops::ControlFlow::Continue(validated) => validated,
        std::ops::ControlFlow::Break(response) => return response,
    };
    let mut context_task = DispatchEvalRequest::inferred("", &req.touched_paths);
    context_task.touches_ml = req.touches_ml;
    context_task.prompt_context = req.prompt_context.clone();
    if let Some(packet) = &req.task_packet {
        if let Err(err) = fw_contract::delegation_contract::validate_task_packet(packet) {
            return error(400, err.code());
        }
        context_task.inspect_packet(packet);
        if !context_task.valid_paths() {
            return error(400, "invalid_touched_paths");
        }
        req.touched_paths = context_task.paths().to_vec();
    }
    req.touches_ml = Some(context_task.has_ml_context());
    let thread_id = &options.thread_id;
    // A retry of an attempt that is still open gets its receipt, not the busy
    // error the first attempt would cause.
    if recovery.is_none()
        && let Some(journal) = config.and_then(|cfg| cfg.journal.as_ref())
        && let Some((id, sent)) = options.prompt_id.as_deref().zip(turn.payload_sha256.as_deref())
        && let Some(response) = journal.open_replay(id, thread_id.as_deref(), sent)
    {
        return response;
    }
    let mut prompt_lock = prompt_lock;
    if recovery.is_none() && let Some(mode) = req.delivery_mode {
        turn.report_delivery = true;
        match prompt_delivery::deliver(mode, &req, &options, config, now) {
            std::ops::ControlFlow::Continue(lock) => prompt_lock = prompt_lock.or(lock),
            std::ops::ControlFlow::Break(response) => return response,
        }
    }
    turn.active = match thread_id.as_deref().zip(config) {
        Some((id, config)) => match config.begin_thread_prompt_with_lock(id, prompt_lock) {
            Some(active) => Some(active),
            None => {
                let restoring = config.prompt_threads.as_ref()
                    .and_then(|store| store.lock().ok())
                    .is_some_and(|store| store.has_active_thread_restore_lock(id).unwrap_or(false));
                return error(409, if restoring { "restore_already_in_flight" } else { "thread_prompt_already_running" });
            }
        },
        None => {
            if let Some(config) = config {
                let Some(guard) = config.begin_unthreaded_prompt() else {
                    return error(503, "occupancy_unavailable");
                };
                turn.unthreaded = Some(guard);
            }
            None
        }
    };
    // A concurrent delivery can finish between observing the thread and taking its slot.
    if recovery.is_none() && req.delivery_mode.is_some() && turn.active.is_some()
        && let Some(cfg) = config
        && prompt_delivery::traced_without_journal(cfg, options.prompt_id.as_deref())
    {
        return error(409, "duplicate_request_id");
    }
    if recovery.is_none()
        && let Some((id, cfg)) = thread_id.as_deref().zip(config)
        && cfg.scheduled_turn
        && cfg.has_held_prompt(id)
    {
        return error(409, "thread_prompt_already_running");
    }
    turn.created_thread = match prompt_new_thread::create_missing(
        &mut req, options.prompt_id.as_deref(), config, now,
    ) {
        Ok(created) => created,
        Err(response) => return response,
    };
    let managed = match crate::managed::load(config) {
        Ok(policy) => policy,
        Err(_) => return error(503, crate::managed::UNAVAILABLE),
    };
    // Snapshot just the submitted field before thread history, attachments or retrieval.
    let submitted = config.filter(|c|c.authenticated_user && !c.scheduled_turn && !c.demo_mode && recovery.is_none())
        .map(|_|req.prompt.clone());
    let requested_auto = prompt_thread_admission::auto_field(req.provider.as_deref());
    let admission = match prompt_thread_admission::admit_thread(
        &mut req, thread_id.as_deref(), snap, services, recovery, managed.as_ref(),
    ) {
        Ok(admission) => admission,
        Err(response) => return response,
    };
    let prompt_thread_admission::ThreadAdmission {
        recording, ref assignment, orchestrator, scheduled_target, ..
    } = admission;
    let toggles = config
        .and_then(|cfg| cfg.task_routing_toggles.as_ref())
        .map(ToggleStore::load)
        .transpose();
    let toggle_unavailable = toggles.is_err();
    let toggle_state = toggles.ok().flatten();

    let mut pacing_status;
    let pacing_snapshot;
    let snap = if toggle_state.is_some() || toggle_unavailable {
        if let Some(state) = &toggle_state {
            pacing_status = std::sync::Arc::new(crate::dispatch_eval::usage::routing_status(snap.status, state));
        } else {
            pacing_status = std::sync::Arc::new(Value::clone(snap.status));
            if let Some(status) = std::sync::Arc::make_mut(&mut pacing_status).as_object_mut() {
                status.insert("pre_reset_burn_settings_unavailable".into(), Value::Bool(true));
            }
        }
        pacing_snapshot = Snapshot { status: &pacing_status, providers: snap.providers };
        &pacing_snapshot
    } else {
        snap
    };

    let ml_isolation = toggle_state
        .as_ref()
        .is_none_or(|s| s.safety_guardrails.claude_ml_context_isolation);
    turn.capture(config, submitted.as_deref(), req.project.as_deref(), &options);
    if let Some((tid, cfg)) = thread_id.as_deref().zip(config) {
        if let Some(store) = cfg.prompt_threads.as_deref()
            && let Ok(guard) = store.lock()
            && let Ok(thread) = guard.get_thread(tid)
        {
            let recorded = persisted_applied_wake_sequences(&thread);
            drop(guard);
            if let Err((status, code)) = cfg
                .prompt_wake_inbox
                .reconcile_applied_wakes(tid, &recorded)
            {
                return error(status, code);
            }
        }
        if req.touches_ml != Some(true)
            && cfg.prompt_wake_inbox.has_pending_ml_account_watch(
                tid, req.provider.as_deref().unwrap_or_default(), req.model.as_deref(), ml_isolation,
            )
        {
            req.touches_ml = Some(true);
        }
    }
    if admission.recorded_thread_ml && admission.saved_route.is_none() {
        req.touches_ml = Some(true);
    }
    context_task.touches_ml = req.touches_ml;
    let is_auto = prompt_thread_admission::auto_field(req.provider.as_deref());
    turn.interactive_pin = config.is_some_and(|cfg| cfg.interactive_browser) && !admission.route_overridden
        && recording.is_some() && !is_auto && turn.account_watch.is_none() && recovery.is_none()
        && !config.is_some_and(|cfg| cfg.scheduled_turn || cfg.schedule_auto);
    let ml_isolation_override = config
        .and_then(|cfg| cfg.task_routing_toggles.as_ref())
        .map(|_| ml_isolation);
    let select_project_provider = |ids: &[String], requested: Option<&str>, ml: bool,
                                   policy: Option<&AutoRoutePolicy>, task: Option<&TaskRoute>| {
        let target = requested.and_then(|p| crate::threads::project_assignment::canonical(p).ok());
        crate::threads::project_assignment::select(ids, requested, |id| {
            (!ml || target.as_deref() == Some(id) || crate::runner::targets::ml_model(id).is_some()) && !toggle_unavailable
                && policy.is_none_or(|p| p.allows_endpoint(crate::runner::targets::built_in_text(id).unwrap_or(id)))
                && task.is_none_or(|route| task_target(route, id).is_some())
                && (orchestrator || !endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), id))
                && (!config.is_some_and(|cfg| cfg.schedule_auto)
                    || schedule_runner::admission::scheduled_allowed(id, managed.as_ref()))
                && (!requested_auto
                    || orchestrator
                    || !crate::dispatch_eval::worker_capped(snap.status, snap.providers, id, now))
                && schedule_runner::admission::project_available(snap, id, orchestrator, now)
        })
    };
    // Decide before applying inline context, selecting an inline provider or requiring
    // an inline executor. Thread admission has already restored persisted pins.
    if recovery.is_none() && admission.saved_route.is_none() && let Some(mut input) = prompt_dispatch::automatic_delegate(
        &req, &options, is_auto, toggle_state.as_ref(), services, turn,
    ) {
        // Workers receive the claimed posts even behind other wakes. Inline turns
        // only receive the mixed inbox window checked above.
        if let prompt_dispatch::PromptRoute::Worker(worker) = &mut input
            && turn.account_watch.is_some_and(|batch| batch.iter().any(batch_wake_notice::wake_is_ml_tainted))
        {
            worker["touches_ml"] = Value::Bool(true);
            context_task.touches_ml = Some(true);
        }
        // History assembly must authorize a concrete member of a restricted
        // project. Keep the worker request Auto so placement still applies its
        // own quotas, assignment checks and permitted fallbacks at launch.
        if let Some(ids) = assignment {
            context_task.inspect_prompt(&req.prompt);
            let ml = context_task.has_ml_context();
            req.provider = match select_project_provider(
                ids, req.provider.as_deref(), ml && ml_isolation, None, None,
            ) {
                Ok(provider) => {
                    if ml
                        && ml_isolation
                        && !crate::runner::targets::ml_target(
                            &provider,
                            req.model.as_deref().unwrap_or_default(),
                        )
                    {
                        req.model = crate::runner::targets::ml_model(&provider).map(str::to_owned);
                    }
                    Some(provider)
                },
                Err(code) => return error(503, code),
            };
        }
        return prompt_dispatch::delegate_turn(
            input, req, &options, &admission, ml_isolation_override, config, services, snap, turn,
        );
    }

    let prompt_context::PromptContext {
        raw_prompt, evidence, core, original_len, mut history_messages,
    } = match prompt_context::apply_context(&mut req, config) {
        Ok(context) => context,
        Err(response) => return response,
    };

    prompt_thread_admission::mark_verified_snapshot(
        &mut history_messages,
        admission.generated_snapshot,
    );

    // Apply persisted recorded-thread ML markers after Core overrides, exempting only
    // an available legacy local native_pin (e.g. a local thread whose title names Bonsai).
    let native_local_pin = admission.saved_route.as_ref().is_some_and(|(p, _)| {
        recording.is_some()
            && assignment.is_none()
            && req.project.is_none()
            && req.provider.is_none()
            && prompt_thread_admission::auto_field(req.model.as_deref())
            && is_local_provider(p)
            && crate::managed::allows(managed.as_ref(), p)
            && !toggle_unavailable
            && !endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), p)
            && schedule_runner::admission::endpoint_flags_available(snap.status, snap.providers, p)
    });
    // apply_context has already consumed the wire history. Inspect the verified
    // messages before an Auto model hint can select a provider.
    if (admission.recorded_thread_ml && !native_local_pin)
        || history_messages.iter().any(|message| message.has_ml_context())
    {
        req.touches_ml = Some(true);
        context_task.touches_ml = Some(true);
    }

    // A saved route is a preference on Auto. Classify the same augmented prompt as
    // select_provider, and keep project selection from reintroducing a denied endpoint.
    let saved_policy = admission.saved_route.as_ref().map(|_| {
        prompt_provider_selection::effective_auto_policy(
            &req, services, snap, toggle_state.as_ref(), managed.as_ref(), orchestrator,
        )
    });
    let mut saved_task = None;
    let mut saved_level = None;
    if let (Some((provider, model)), Some(policy)) = (&admission.saved_route, &saved_policy)
        && prompt_thread_admission::auto_field(req.provider.as_deref())
        && prompt_thread_admission::auto_field(req.model.as_deref())
    {
        if policy.excludes_ml_target(provider, Some(model)) {
            return error(409, "claude_ml_context_excluded");
        }
        if !crate::managed::allows(managed.as_ref(), provider) {
            return error(403, crate::managed::DENIED);
        }
        // Legacy native turns without a provider reuse a non-project pin, including
        // quota recovery. Project Auto always checks the selected member below.
        let native_pin = recording.is_some() && assignment.is_none()
            && req.project.is_none() && req.provider.is_none();
        let interactive_pin = native_pin && config.is_some_and(|cfg| cfg.interactive_browser)
            && turn.account_watch.is_none();
        if toggle_unavailable {
            return error(503, "auto_routing_unavailable");
        }
        if !native_pin && !classify_attachments(&req.attachments).has_raw_media {
            saved_task = match configured_task_route_with_rule(
                config, toggle_state.as_ref(), policy, &req.prompt, &req.touched_paths, snap, now,
            ) {
                Ok(configured) => configured,
                Err(code) => return error(503, code),
            };
        }
        let ml_ok = !policy.claude_ml_context_isolation
            || !policy.task.as_ref().is_some_and(DispatchEvalRequest::has_ml_context)
            || (interactive_pin && crate::runner::targets::ml_model(provider).is_some())
            || crate::runner::targets::ml_target(provider, model);
        let level = saved_task.as_ref().and_then(|task| {
            prompt_provider_selection::saved_task_effort(task, provider, model, policy, snap.providers)
        });
        if ml_ok
            && (saved_task.is_none() || level.is_some())
            && !endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), provider)
            && (native_pin || !crate::dispatch_eval::worker_capped(snap.status, snap.providers, provider, now))
            && schedule_runner::admission::endpoint_flags_available(snap.status, snap.providers, provider)
            && (native_pin
                || prompt_provider_selection::allows_saved_route(&req, provider, model, policy, config))
        {
            saved_level = level.map(|level| (model.as_str(), level));
            turn.interactive_pin = interactive_pin;
            req.provider = Some(provider.clone());
            if !model.is_empty() && !model.eq_ignore_ascii_case("auto") {
                req.model = Some(model.clone());
            }
            req.resolved_model = None;
        }
    }

    let saved_task = saved_task.as_ref().map(|(route, _)| route);
    if let Some(ids) = assignment {
        let target = req.provider.as_deref().and_then(|p| crate::threads::project_assignment::canonical(p).ok());
        context_task.inspect_recorded_prompt(&req.prompt, &history_messages);
        let ml = context_task.has_ml_context();
        let provider = match select_project_provider(
            ids, req.provider.as_deref(), ml && ml_isolation, saved_policy.as_ref(), saved_task,
        ) {
            Ok(id) => id,
            Err(code) => return error(503, code),
        };
        if scheduled_target {
            if target.as_ref() != Some(&provider) {
                return error(503, "project_provider_unavailable");
            }
        } else if provider == "auto" || target.as_ref() != Some(&provider) {
            turn.interactive_pin = false;
            req.model = None;
            req.resolved_model = None;
        }
        if ml
            && ml_isolation
            && (is_auto || admission.route_overridden || target.as_ref() != Some(&provider))
            && !crate::runner::targets::ml_target(
                &provider,
                req.model.as_deref().unwrap_or_default(),
            )
        {
            req.model = crate::runner::targets::ml_model(&provider).map(str::to_owned);
        }
        req.provider = Some(provider);
    }
    // The thread's level, unless this request names its own.
    let effort_open = prompt_thread_admission::auto_field(req.effort.as_deref());
    let thread_effort = admission.saved_effort.as_deref().filter(|_| effort_open);
    let mut task_effort = None;
    if let Some((model, effort)) = saved_task
        .zip(req.provider.as_deref())
        .and_then(|(task, provider)| task_target(task, provider))
    {
        if prompt_thread_admission::auto_field(req.model.as_deref()) {
            req.model = Some(model.to_owned());
        }
        // select_provider ranks this below the thread's level once the final model is known.
        let level = saved_level
            .filter(|(id, _)| req.model.as_deref() == Some(*id))
            .map_or(effort, |(_, level)| level);
        task_effort = effort_open.then_some(level);
    }
    let preferences = match model_preferences(&req) {
        Ok(preferences) => preferences,
        Err(response) => return response,
    };
    let raw_provider = req
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    // Explicit targets only. Never add local commands to Auto or schedule candidates.
    let harness = match crate::custom_harnesses::lookup(
        config.and_then(|cfg| cfg.harness_dir.as_deref()), raw_provider.as_deref(),
    ) {
        Ok(harness) => harness,
        Err(response) => return response,
    };
    let custom = config.and_then(|cfg| cfg.harness_dir.as_deref())
        .zip(raw_provider.as_deref())
        .and_then(|(dir, id)| crate::provider_ingest::runtime::candidate(dir, id))
        .map(|record| crate::provider_ingest::runtime::CustomPrompt {
            record,
            quote: toggle_state.as_ref().and_then(crate::cache_advice::armed).cloned(),
            monitor: config.map(|cfg| cfg.cache_monitor.as_ref()),
        });
    let executor_opt = harness.as_ref().map(|h| h as &dyn PromptExecutor)
        .or_else(|| custom.as_ref().map(|p| p as &dyn PromptExecutor))
        .or_else(|| config.and_then(|cfg| cfg.prompt_executor.as_deref()));
    let local_auto_fallback = executor_opt.is_some_and(PromptExecutor::supports_local_auto_fallback);
    let is_auto = matches!(raw_provider.as_deref(), None | Some("auto"));
    let has_image = req.attachments.iter().any(is_image_attachment);

    if (assignment.is_some() || scheduled_target) && !is_auto && (toggle_unavailable || !orchestrator &&
        endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), raw_provider.as_deref().unwrap_or_default())) {
        return error(503, "project_provider_unavailable");
    }
    let scheduled_providers;
    let scheduled_snapshot;
    let snap = if config.is_some_and(|cfg| cfg.schedule_auto) {
        scheduled_providers = schedule_runner::admission::auto_providers(
            snap, assignment.as_deref(), orchestrator, toggle_unavailable, managed.as_ref(),
        );
        scheduled_snapshot = Snapshot { status: snap.status, providers: &scheduled_providers };
        &scheduled_snapshot
    } else {
        snap
    };
    let context = ProviderContext {
        snap,
        managed: managed.as_ref(),
        toggle_state: toggle_state.as_ref(),
        raw_provider: raw_provider.as_deref(),
        executor: executor_opt,
        has_harness: harness.is_some(),
        has_image,
        local_auto_fallback: local_auto_fallback && !config.is_some_and(|cfg| cfg.schedule_auto),
        orchestrator,
        thread_effort,
        task_effort,
    };
    let SelectedProvider {
        mut target,
        requested_model,
        auto_route_policy,
        cloud_risk,
        configured_rule,
    } = match select_provider(&req, preferences, services, context) {
        Ok(selection) => selection,
        Err(response) => return response,
    };
    if let Some(held) = recovery {
        held.restore_permission(&mut target);
    }

    let Some(executor) = executor_opt else {
        return error(503, "prompt_executor_unavailable");
    };

    if has_image && !is_vision_provider(&target.provider) {
        return vision_error_response(&vision_unavailable());
    }

    let client_request_id = req.client_request_id.clone();
    turn.asynchronous = req.asynchronous;
    let touched_paths = req.touched_paths.clone();
    let (mut resolved, mut augmentation) = match prepare_prompt(
        req,
        services,
        &raw_prompt,
        (core.len() > 0).then_some(original_len),
        &options,
        auto_route_policy.as_ref(), toggle_state.as_ref(),
        target,
        history_messages,
    ) {
        Ok(prepared) => prepared,
        Err(response) => return response,
    };

    if auto_route_policy.is_none()
        && admission.recording.is_some()
        && !has_image
        && fw_core::providers::codex_api_id(&resolved.provider).is_none()
        && resolved
            .model
            .as_deref()
            .is_none_or(|m| m.is_empty() || m.eq_ignore_ascii_case("auto"))
    {
        // A pool must keep its endpoint-specific defaults until dispatch; a named
        // native target resolves its configured canonical model before recording.
        resolved.model = executor
            .loopback_default(&resolved.provider)
            .map(|(_, model)| model.to_owned());
    }
    let touches_ml = context_task.has_ml_context();
    let mut explicit = match prompt_dispatch::explicit_policy(
        auto_route_policy.as_ref(), config, toggle_state.as_ref(), context_task, &raw_prompt, &resolved, turn.interactive_pin,
    ) {
        Ok(policy) => policy,
        Err(response) => return response,
    };
    if explicit.is_none()
        && AutoRouteTier::from_provider(&resolved.provider) == AutoRouteTier::Cloud
    {
        let mut peers =
            providers_with_effective_holds(snap.status, snap.providers, toggle_state.as_ref());
        disable_provider_in_map(&mut peers, &resolved.provider);
        let fallback_policy;
        let policy_ref = match auto_route_policy.as_ref() {
            Some(p) => Some(p),
            None if touches_ml => {
                let mut p = AutoRoutePolicy::default();
                p.sync_ml_isolation(toggle_state.as_ref());
                p.task = Some(DispatchEvalRequest {
                    touches_ml: Some(true),
                    ..DispatchEvalRequest::inferred("", &touched_paths)
                });
                fallback_policy = p;
                Some(&fallback_policy)
            }
            None => None,
        };
        let risk = if policy_ref.is_some_and(|p| p.is_high_risk) {
            RiskLevel::High
        } else {
            cloud_risk
        };
        turn.defer_cloud_window = if has_image {
            policy_ref.is_some_and(|p| {
                select_vision_candidate_from_map(
                    snap.status, &peers, Some(executor), p, risk, toggle_state.as_ref(), now,
                )
                .is_ok()
            })
        } else {
            configured_rule.as_ref().is_some_and(|rule| {
                select_task_route_from_providers(
                    &Snapshot { status: snap.status, providers: &peers },
                    rule, policy_ref, toggle_state.as_ref(), true, false, now,
                )
                .is_ok()
            }) || select_cloud_candidate(
                snap.status, &peers, risk, policy_ref, toggle_state.as_ref(), true, now,
            )
            .is_ok()
        };
    }
    let cli_arguments = executor.uses_cli_arguments(
        &resolved, auto_route_policy.as_ref().is_some_and(|p| p.task_routing_applied),
    );
    let mut deferred = None;
    let record = prompt_recording::PromptRecord {
        admission: &admission, thread_id: thread_id.as_deref(), raw_prompt: &raw_prompt,
        has_harness: harness.is_some(), cli_arguments, ml_isolation: ml_isolation_override,
        config, now, recovery,
    };
    let user_message = match prompt_recording::record_prompt(
        record, &mut resolved, core, turn, explicit.as_mut(), Some(&mut deferred),
    ) {
        Ok(message) => message,
        Err(response) => return response,
    };
    turn.deferred_restore = deferred.map(|(sha, _)| sha);
    // The durable user message now owns these uploads, even if the provider
    // is interrupted or the asynchronous acknowledgement never arrives.
    if user_message.as_ref()
        .and_then(|message| message.metadata.as_ref())
        .and_then(|metadata| metadata.get("upload_ids"))
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty())
    {
        augmentation.commit_uploads();
    }
    if let Some(active) = turn.active.as_ref() {
        active.bind_request(client_request_id, options.prompt_id.clone());
    }
    if turn.asynchronous {
        if user_message.is_none() && turn.log.is_none() {
            return error(503, "thread_message_unavailable");
        }
        if let Some(accept) = config.and_then(|cfg| cfg.accept_prompt.as_ref()) {
            let mut receipt = json!({
                "ok":true, "accepted":true, "prompt_id":options.prompt_id, "thread_id":thread_id
            });
            if turn.report_delivery {
                receipt["delivered_mode"] = json!(prompt_delivery::STARTED);
            }
            accept(json_response(202, &receipt));
        }
    }
    augmentation.retrieve_accepted(
        &mut resolved,
        &mut explicit,
        &AdmittedLimits {
            cli_arguments,
            history_window: turn.history_window,
            interactive_pin: turn.interactive_pin,
            supplement_bytes: config
                .and_then(|cfg| cfg.frozen_context.as_ref())
                .map(|_| crate::context_packet::Audience::Orchestrator.bytes()),
        },
        config,
    );
    turn.note_retrieval(&augmentation);
    let dispatch = prompt_dispatch::Dispatch {
        recording: recording.is_some(),
        recorded_prompt: user_message.as_ref().map_or(&raw_prompt, |message| &message.content),
        touched_paths: &touched_paths, explicit,
        executor, snap, managed: managed.as_ref(), assignment: assignment.as_deref(),
        toggle_state, toggle_unavailable, orchestrator, has_image, local_auto_fallback,
        requested_model, cloud_risk, configured_rule, touches_ml, thread_effort,
    };
    let outcome = match prompt_dispatch::dispatch(
        dispatch, &mut resolved, auto_route_policy.as_ref(), services, turn, &mut augmentation,
    ) {
        Ok(outcome) => outcome,
        Err(response) => return response,
    };
    let execution = PromptExecution {
        result: outcome.result,
        attempts: outcome.attempts,
        resolved,
        augmentation: Some(augmentation),
        auto_route_policy,
        started: outcome.started,
        evidence,
        has_image,
        user_message,
        sent: Some(outcome.sent),
    };
    execution_response(execution, &options, services, snap, recording, recovery, turn)
}
