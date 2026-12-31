//! Validate model preferences and resolve an explicit, configured or automatic provider.

use super::*;

use fw_core::managed_policy::ManagedPolicy;

pub(super) struct ModelPreferences {
    requested_model: Option<String>,
    effort: Option<String>,
    permission_mode: Option<ClaudePermissionMode>,
    explicit_permission_mode: bool,
}

pub(super) fn model_preferences(req: &PromptRequest) -> Result<ModelPreferences, Response> {
    let req_resolved_model = match req
        .resolved_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            if !valid_prompt_meta_field(raw, MAX_PROMPT_META_FIELD_LEN) {
                return Err(error(400, "invalid_model"));
            }
            if is_forbidden_model(raw) {
                return Err(error(400, "forbidden_model"));
            }
            // `resolved_model` is a UI display hint (e.g. "Claude Sonnet 5.5"); only a
            // dispatchable model id may become the requested model, otherwise the CLI
            // model check rejects the whole prompt as `invalid_request`.
            validate_model(raw).is_ok().then(|| raw.to_owned())
        }
        None => None,
    };

    let requested_model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(req_resolved_model)
        .filter(|model| !model.eq_ignore_ascii_case("auto"));
    if let Some(ref model) = requested_model
        && is_forbidden_model(model)
    {
        return Err(error(400, "forbidden_model"));
    }

    let effort = match req
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let norm = raw.to_ascii_lowercase();
            if !super::request_validation::model_effort(requested_model.as_deref(), &norm) {
                return Err(error(400, "invalid_effort"));
            }
            if norm == "auto" { None } else { Some(norm) }
        }
        None => None,
    };

    let permission_mode = match resolve_claude_permission_mode(
        req.permission_mode.as_deref(),
        std::env::var(CLAUDE_PERMISSION_MODE_ENV).ok().as_deref(),
    ) {
        Ok(mode) => mode,
        Err(()) => return Err(error(400, INVALID_PERMISSION_MODE_ERROR)),
    };
    let explicit_permission_mode = req
        .permission_mode
        .as_deref()
        .is_some_and(|raw| !raw.trim().is_empty());
    Ok(ModelPreferences {
        requested_model,
        effort,
        permission_mode,
        explicit_permission_mode,
    })
}

pub(super) struct PromptTarget {
    pub provider: String,
    pub resolved_model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<ClaudePermissionMode>,
    pub agy_mode: HeadlessMode,
}

pub(super) struct SelectedProvider {
    pub target: PromptTarget,
    pub requested_model: Option<String>,
    pub auto_route_policy: Option<AutoRoutePolicy>,
    pub cloud_risk: RiskLevel,
    pub configured_rule: Option<AutoRoutingRule>,
}

pub(super) struct ProviderContext<'a> {
    pub snap: &'a Snapshot<'a>,
    pub managed: Option<&'a ManagedPolicy>,
    pub toggle_state: Option<&'a ToggleState>,
    pub raw_provider: Option<&'a str>,
    pub executor: Option<&'a dyn PromptExecutor>,
    pub has_harness: bool,
    pub has_image: bool,
    pub local_auto_fallback: bool,
    pub orchestrator: bool,
    /// Applied below the request's own effort and above every default.
    pub thread_effort: Option<&'a str>,
    /// The matched task rule's level, applied when the thread has no usable one.
    pub task_effort: Option<EffortLevel>,
}

/// The limit a prompt's thread sets, whichever provider ends up running it.
/// Missing or invalid state cannot authorize unattended tools.
pub(super) fn thread_permission_limit_with_unset(
    thread_id: Option<&str>,
    config: Option<&WebHostConfig>,
    unset: PermissionMode,
) -> PermissionMode {
    let Some(id) = thread_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return unset;
    };
    config
        .and_then(|cfg| cfg.prompt_threads.as_ref())
        .and_then(|store| store.lock().ok()?.headless_permission_limit(id, unset).ok())
        .unwrap_or(PermissionMode::ReadOnly)
}

/// The limit a prompt's thread sets, whichever provider ends up running it.
/// Missing or invalid state cannot authorize unattended tools.
pub(crate) fn thread_permission_limit(
    thread_id: Option<&str>,
    config: Option<&WebHostConfig>,
) -> PermissionMode {
    let unset = if config.is_some_and(|cfg| cfg.account_watch) {
        PermissionMode::AutoAcceptEdits
    } else {
        PermissionMode::FullAccess
    };
    thread_permission_limit_with_unset(thread_id, config, unset)
}

fn headless_mode(
    req: &PromptRequest,
    config: Option<&WebHostConfig>,
    managed: Option<RuntimeMode>,
) -> HeadlessMode {
    let read_only = req.read_only == Some(true)
        || config.is_some_and(|cfg| cfg.scheduled_turn && !cfg.schedule_unattended);
    let mode = HeadlessMode::resolve(req.mode.as_deref(), read_only, managed)
        .limit(thread_permission_limit(req.thread_id.as_deref(), config));
    match config.and_then(|cfg| cfg.schedule_target_limit) {
        Some(limit) => mode.limit(limit),
        None => mode,
    }
}

pub(super) fn effective_auto_policy(
    req: &PromptRequest,
    services: PromptServices<'_>,
    snap: &Snapshot<'_>,
    toggle_state: Option<&ToggleState>,
    managed: Option<&ManagedPolicy>,
    orchestrator: bool,
) -> AutoRoutePolicy {
    let mut policy = AutoRoutePolicy::from_stores(
        services.auto_policy,
        services.provider_eval,
        &req.prompt,
        &req.touched_paths,
        services.now,
    );
    if services.config.is_some_and(|cfg| cfg.task_routing_toggles.is_some()) || toggle_state.is_some() {
        policy.sync_ml_isolation(toggle_state);
    }
    if req.touches_ml == Some(true) {
        policy.task.get_or_insert_with(|| DispatchEvalRequest::inferred("", &req.touched_paths))
            .touches_ml = Some(true);
    }
    policy.managed = managed.cloned();
    if !orchestrator {
        apply_pacing_holds_to_policy(&mut policy, snap.status, snap.providers, toggle_state);
    }
    policy
}

pub(super) fn allows_saved_route(
    req: &PromptRequest,
    provider: &str,
    model: &str,
    policy: &AutoRoutePolicy,
    config: Option<&WebHostConfig>,
) -> bool {
    let endpoint = match schedule_runner::admission::cloud_kind(provider) {
        Some(ProviderKind::Antigravity) => "gemini",
        Some(kind) => kind.as_str(),
        None => crate::runner::targets::built_in_text(provider).unwrap_or(provider),
    };
    if !policy.allows_endpoint(endpoint)
        || ((is_local_provider(endpoint) || endpoint == COLAB_PROVIDER)
            && !policy.is_candidate_capable(endpoint, model))
    {
        return false;
    }
    if req.attachments.iter().any(is_image_attachment) {
        return is_vision_provider(provider)
            && config.and_then(|cfg| cfg.prompt_executor.as_deref()).is_none_or(|exec| {
                exec.vision_provider_available(provider)
                    || (matches!(provider, "agy" | "antigravity" | "gemini")
                        && (exec.vision_provider_available("antigravity")
                            || exec.vision_provider_available("gemini")))
            });
    }
    true
}

/// A provider's winning model cannot lend its offer or effort to a saved sibling.
pub(super) fn saved_task_effort(
    (route, rule): &(TaskRoute, AutoRoutingRule),
    provider: &str,
    model: &str,
    policy: &AutoRoutePolicy,
    providers: &Value,
) -> Option<EffortLevel> {
    use crate::dispatch_eval::{canonical_id, capability_id, effort_matrix};

    let (selected, effort) = task_target(route, provider)?;
    if selected == model {
        return Some(effort);
    }
    if rule.is_pro() || rule.is_pinned()
        || matches!(rule.tier, TaskTier::Complex | TaskTier::Deep | TaskTier::Critical)
    {
        return None;
    }
    if prompt_thread_admission::auto_field(Some(model)) {
        return Some(effort);
    }
    let kind = schedule_runner::admission::cloud_kind(provider)?;
    let canonical = canonical_id(model);
    let score_id = capability_id(policy, kind.as_str(), model, canonical);
    if !policy.is_candidate_capable(kind.as_str(), score_id) {
        return None;
    }
    let target = effort_matrix::target(canonical, rule.tier)?;
    let wanted = if rule.effort == rule.tier.default_effort() { target } else { rule.effort };
    effort_matrix::saved_effort(providers, kind, canonical, wanted)
}

/// Only the primary and admitted alternatives can satisfy a configured task rule.
pub(super) fn task_target<'a>(route: &'a TaskRoute, provider: &str) -> Option<(&'a str, EffortLevel)> {
    if provider_name_aliases(&route.provider).contains(&provider) {
        return Some((&route.model, route.effort));
    }
    route.alternatives.iter()
        .find(|alt| provider_name_aliases(alt.provider.as_str()).contains(&provider))
        .map(|alt| (alt.model.as_str(), alt.effort))
}

/// The thread's saved effort, unless the selected model does not support it.
pub(crate) fn supported_thread_effort(
    saved: Option<&str>,
    model: Option<&str>,
    provider: &str,
    providers: &Value,
) -> Option<String> {
    let carbon = model.is_some_and(fw_core::direct_cli_runner::is_carbon);
    saved
        .filter(|level| {
            if let Some(model) = model
                && let Some(kind) = ProviderKind::ALL.into_iter()
                    .find(|&kind| provider_aliases(kind).contains(&provider))
                && !crate::dispatch_eval::effort_matrix::offers_level(providers, kind, model, Some(level))
            {
                return false;
            }
            if carbon {
                fw_core::direct_cli_runner::CARBON_EFFORTS.contains(level)
            } else {
                super::request_validation::model_effort(model, level)
            }
        })
        .map(str::to_owned)
}

pub(super) fn select_provider(
    req: &PromptRequest,
    preferences: ModelPreferences,
    services: PromptServices<'_>,
    context: ProviderContext<'_>,
) -> Result<SelectedProvider, Response> {
    let ProviderContext {
        snap,
        managed,
        toggle_state,
        raw_provider,
        executor: executor_opt,
        has_harness,
        has_image,
        local_auto_fallback,
        orchestrator,
        thread_effort,
        task_effort,
    } = context;
    let PromptServices {
        config,
        now,
        ..
    } = services;
    let ModelPreferences {
        requested_model,
        effort,
        permission_mode,
        explicit_permission_mode,
    } = preferences;
    let is_auto = matches!(raw_provider, None | Some("auto"));
    let attachment_reqs = classify_attachments(&req.attachments);
    let mut auto_route_policy = if is_auto {
        let mut policy = effective_auto_policy(req, services, snap, toggle_state, managed, orchestrator);
        policy.requirements.requires_vision = attachment_reqs.has_image || has_image;
        policy.requirements.requires_raw_media = attachment_reqs.has_raw_media || has_image;
        Some(policy)
    } else {
        None
    };

    let cloud_risk = if auto_route_policy.as_ref().is_some_and(|p| p.is_high_risk) {
        RiskLevel::High
    } else {
        RiskLevel::Medium
    };

    let (configured_route, configured_rule) = if let Some(policy) = auto_route_policy.as_mut()
        && requested_model.is_none()
        && !policy.requirements.requires_raw_media
    {
        match configured_task_route_with_rule(
            config,
            toggle_state,
            policy,
            &req.prompt,
            &req.touched_paths,
            snap,
            now,
        ) {
            Ok(Some((route, rule))) => {
                policy.task_routing_applied = true;
                (Some(route), Some(rule))
            }
            Ok(None) => (None, None),
            Err(code) => return Err(error(503, code)),
        }
    } else {
        (None, None)
    };
    let mut admitted_effort = None;
    let (provider, resolved_model) = match raw_provider {
        None | Some("auto") if has_image => {
            match select_vision_candidate_from_map(
                snap.status,
                snap.providers,
                executor_opt,
                auto_route_policy.as_ref().expect("auto image policy"),
                cloud_risk,
                toggle_state,
                now,
            ) {
                Ok(route) => {
                    admitted_effort = Some(route.effort);
                    (route.provider, Some(route.model))
                }
                Err(err) => return Err(vision_error_response(&err)),
            }
        }
        None | Some("auto") if configured_route.is_some() => {
            let route = configured_route.as_ref().expect("configured route");
            (route.provider.clone(), Some(route.model.clone()))
        }
        None | Some("auto") => {
            let policy = auto_route_policy
                .as_ref()
                .expect("auto_route_policy initialized for auto");
            let inferred_opt = requested_model
                .as_deref()
                .and_then(infer_provider_from_model)
                .filter(|provider| !policy.excludes_ml_target(provider,requested_model.as_deref()));

            let eligible_inferred = inferred_opt.filter(|_| !policy.requirements.requires_raw_media);
            if policy.is_high_risk {
                let cloud_inferred = eligible_inferred.filter(|p| {
                    policy.allows_endpoint(p)
                        && !endpoint_is_held(snap.status, snap.providers, toggle_state, p)
                });
                if let Some(inferred) = cloud_inferred {
                    (inferred.to_owned(), requested_model.clone())
                } else {
                    match select_cloud_candidate(
                        snap.status,
                        snap.providers,
                        RiskLevel::High,
                        Some(policy),
                        toggle_state,
                        true,
                        now,
                    ) {
                        Ok(route) => {
                            admitted_effort = Some(route.effort);
                            (route.provider.as_str().to_owned(), Some(route.model))
                        }
                        Err("forbidden_model") => return Err(error(400, "forbidden_model")),
                        Err(_) => return Err(error(503, "no_eligible_provider")),
                    }
                }
            } else {
                let inferred_allowed = eligible_inferred.filter(|inferred| {
                    policy.allows_endpoint(inferred)
                        && !endpoint_is_held(snap.status, snap.providers, toggle_state, inferred)
                        && ((!is_local_provider(inferred) && *inferred != "colab")
                            || policy.is_candidate_capable(
                                inferred,
                                requested_model.as_deref().unwrap_or_default(),
                            ))
                });
                if let Some(inferred) = inferred_allowed {
                    (inferred.to_owned(), requested_model.clone())
                } else if local_auto_fallback
                    && !policy.requirements.requires_raw_media
                    && (!policy.claude_ml_context_isolation || !policy.ml_isolation())
                    && (policy.allows_tier(AutoRouteTier::Local)
                        || policy.allows_tier(AutoRouteTier::Colab))
                {
                    let model_for_auto = if inferred_opt.is_some() {
                        None
                    } else {
                        requested_model.clone()
                    };
                    ("auto".to_owned(), model_for_auto)
                } else if policy.allows_tier(AutoRouteTier::Cloud) {
                    match select_cloud_candidate(
                        snap.status,
                        snap.providers,
                        RiskLevel::Medium,
                        Some(policy),
                        toggle_state,
                        false,
                        now,
                    ) {
                        Ok(route) => {
                            let model = requested_model.clone().filter(|_| inferred_opt.is_none())
                                .unwrap_or_else(|| route.model.clone());
                            if model == route.model { admitted_effort = Some(route.effort); }
                            (route.provider.as_str().to_owned(), Some(model))
                        }
                        Err("forbidden_model") => return Err(error(400, "forbidden_model")),
                        Err(_) => return Err(error(503, "no_eligible_provider")),
                    }
                } else {
                    return Err(error(503, "no_eligible_provider"));
                }
            }
        }
        Some(explicit) => {
            let id = config
                .and_then(|cfg| cfg.t3_quota.codex_api_id(explicit))
                .unwrap_or(explicit);
            if !has_harness && !valid_provider_name(id) {
                return Err(error(400, "invalid_provider"));
            }
            (id.to_owned(), requested_model.clone())
        }
    };

    // History assembly verifies concrete targets before dispatch_auto runs.
    let resolved_model = if auto_route_policy.as_ref().is_some_and(|p| {
        p.claude_ml_context_isolation
            && p.ml_isolation()
            && !crate::runner::targets::ml_target(
                &provider,
                resolved_model.as_deref().unwrap_or_default(),
            )
    }) {
        crate::runner::targets::ml_model(&provider).map(str::to_owned)
    } else {
        resolved_model
    };
    if let Some(ref model) = resolved_model
        && is_forbidden_model(model)
    {
        return Err(error(400, "forbidden_model"));
    }

    if provider != "auto" && !crate::managed::allows(managed, &provider) {
        return Err(error(403, crate::managed::DENIED));
    }
    if config.is_some_and(|cfg| cfg.scheduled_turn)
        && let Err(code) = schedule_runner::admission::check_scheduled_mode(&provider, managed)
    {
        return Err(error(403, code));
    }
    // Provider Auto is not agy's sandbox-enabling execution mode. Carry both
    // choices even if a different provider is tried first.
    let ceiling = managed.and_then(|p| p.limits.max_runtime_mode);
    let agy_mode = headless_mode(req, config, ceiling);
    if provider == "claude"
        && explicit_permission_mode
        && exceeds_managed_ceiling(permission_mode, ceiling)
    {
        return Err(error(403, "runtime_mode_ceiling"));
    }

    if let Some(level) = effort.as_deref()
        && resolved_model.is_some()
        && supported_thread_effort(Some(level), resolved_model.as_deref(), &provider, snap.providers).is_none()
    {
        return Err(error(400, "invalid_effort"));
    }
    // A saved level is a preference, so a model that lacks it uses its own default.
    let effort = effort
        .or_else(|| supported_thread_effort(thread_effort, resolved_model.as_deref(), &provider, snap.providers))
        .or_else(|| task_effort.map(|level| level.as_str().to_owned()))
        .or_else(|| configured_route.as_ref().map(|route| route.effort.as_str().to_owned()))
        .or_else(|| admitted_effort.map(|level| level.as_str().to_owned()));
    // Auto routing may select Helium after the initial request validation.
    if resolved_model.as_deref().is_some_and(fw_core::direct_cli_runner::is_helium)
        && effort.as_deref().is_some_and(|e| !matches!(e, "low" | "medium" | "high" | "xhigh"))
    {
        return Err(error(400, "invalid_effort"));
    }
    let effort = effort.or_else(|| {
        prompt_fast_path::default_effort(req.thread_id.as_deref(), &provider, resolved_model.as_deref())
            .map(str::to_owned)
    });
    let tier = configured_rule.as_ref().map(|rule| rule.tier).unwrap_or_else(|| {
        if cloud_risk == RiskLevel::High { TaskTier::Deep } else { TaskTier::Standard }
    });
    let effort = crate::dispatch_eval::effort_matrix::explicit_gemini_effort(resolved_model.as_deref(), effort, tier);
    Ok(SelectedProvider {
        target: PromptTarget {
            provider,
            resolved_model,
            effort,
            permission_mode,
            agy_mode,
        },
        requested_model,
        auto_route_policy,
        cloud_risk,
        configured_rule,
    })
}
