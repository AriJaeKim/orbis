//! Auto provider fallback across loopback and cloud providers.

use super::*;
use super::prompt_provider_selection::supported_thread_effort;

mod restore;
pub(crate) use restore::RestoreSource;

pub(crate) struct AutoFallbackContext {
    pub(crate) restore: Option<RestoreSource>,
    pub(crate) status: std::sync::Arc<Value>,
    pub(crate) providers: Value,
    pub(crate) policy: AutoRoutePolicy,
    pub(crate) cloud_risk: RiskLevel,
    pub(crate) has_image: bool,
    pub(crate) local_auto_fallback: bool,
    pub(crate) scheduled_auto: bool,
    pub(crate) requested_model: Option<String>,
    pub(crate) task_rule: Option<AutoRoutingRule>,
    pub(crate) toggles: Option<ToggleState>,
    /// The thread's saved level, kept on every next model that supports it.
    pub(crate) thread_effort: Option<String>,
    pub(crate) now: DateTime<Utc>,
}

pub(crate) struct AutoFallbackSuccess {
    pub(crate) output: PromptExecutionOutput,
    pub(crate) attempts: Vec<PromptAttemptRecord>,
}

pub(crate) struct AutoFallbackFailure {
    pub(crate) error: PromptError,
    pub(crate) no_eligible_provider: bool,
    pub(crate) attempts: Vec<PromptAttemptRecord>,
}

mod candidates;
pub(super) use candidates::{format_candidate_label, loopback_model_override, model_for_fallback_provider};

pub(crate) fn dispatch_auto(
    executor: &dyn PromptExecutor,
    initial_request: &ResolvedPromptRequest,
    trace_store: Option<&PromptTraceStore>,
    mut ctx: AutoFallbackContext,
    handoff: &mut dyn FnMut(),
) -> Result<AutoFallbackSuccess, AutoFallbackFailure> {
    initial_request.inspect_outbound(&mut ctx.policy);
    let ml = ctx.policy.task.as_ref().is_some_and(DispatchEvalRequest::has_ml_context);
    if ml && !ctx.policy.ml_isolation() {
        ctx.policy.matched_rules.push("ml_isolation".into());
    }
    let trace_pid = initial_request
        .prompt_id
        .as_deref()
        .map(str::trim)
        .filter(|id| is_valid_thread_output_id(id));
    // Even clients without a public prompt id need streaming tool detection.
    let private_trace = PromptTraceStore::new();
    let (store, pid) = trace_store.zip(trace_pid).unwrap_or((&private_trace, "auto_attempt"));
    store.defer_terminal(pid, true);

    let total_started = Instant::now();
    let mut attempts: Vec<PromptAttemptRecord> = Vec::new();
    let mut remaining_providers =
        providers_with_effective_holds(&ctx.status, &ctx.providers, ctx.toggles.as_ref());
    if ctx.has_image {
        disable_provider_in_map(&mut remaining_providers, "bonsai");
    }

    let mut capacity_refused = false;
    let mut cloud_capacity = false;
    let mut tried_loopback = initial_request.provider == "auto";
    let mut current_req = initial_request.clone();
    let mut last_err: Option<PromptError> = None;
    let mut no_eligible_provider = false;
    let mut only_local_attempts = true;
    let mut only_unavailable = true;

    // An ML Claude decline has up to three non-Claude retries.
    let mut attempt_limit = MAX_AUTO_FALLBACK_CANDIDATES;
    for attempt_num in 1..=MAX_AUTO_FALLBACK_CANDIDATES + 3 {
        let attempt_started = Instant::now();
        // A local model hint can try a named endpoint, then the loopback pool,
        // before the first cloud selection. Preserve actual cloud failures.
        only_local_attempts &= current_req.provider == "auto" || is_local_provider(&current_req.provider);
        let is_cloud_candidate = current_req.provider != "auto"
            && AutoRouteTier::from_provider(&current_req.provider) == AutoRouteTier::Cloud;
        let selected_model = current_req.model.clone();
        if ctx.policy.claude_ml_context_isolation
            && ctx.policy.ml_isolation()
            && is_cloud_candidate
            && !crate::runner::targets::ml_target(
                &current_req.provider,
                current_req.model.as_deref().unwrap_or_default(),
            )
        {
            current_req.model = crate::runner::targets::ml_model(&current_req.provider).map(str::to_owned);
        }
        let restore = ctx.restore.as_ref().map_or(Ok(()), |source| {
            source.prepare(&mut current_req, &mut ctx.policy)
        });
        let raw_res = if thread_prompt_interrupted() {
            Err(PromptError::InvalidInput("prompt_interrupted".into()))
        } else if let Err(err) = restore {
            Err(err)
        } else if current_req.model != selected_model
            && current_req.effort.is_some()
            && supported_thread_effort(
                current_req.effort.as_deref(), current_req.model.as_deref(),
                &current_req.provider, &remaining_providers,
            ).is_none()
        {
            // ML isolation can replace the model either here or during history restoration.
            Err(PromptError::InvalidInput("invalid_effort".into()))
        } else if ctx.policy.excludes_ml_target(&current_req.provider, current_req.model.as_deref()) {
            Err(PromptError::Unavailable("claude_ml_context_excluded".into()))
        } else if ctx.policy.claude_ml_context_isolation
            && ctx.policy.ml_isolation()
            && !crate::runner::targets::ml_target(
                &current_req.provider, current_req.model.as_deref().unwrap_or_default(),
            )
        {
            Err(PromptError::Unavailable("ml_provider_excluded".into()))
        } else if current_req.provider != "auto" && !crate::managed::allows(ctx.policy.managed.as_ref(), &current_req.provider) {
            Err(PromptError::Unavailable(crate::managed::DENIED.into()))
        } else {
            // A retry can switch from native HTTP to a bounded CLI prompt.
            current_req.prompt_id = Some(pid.to_owned());
            let budget = if executor.uses_cli_arguments(&current_req, ctx.policy.task_routing_applied) {
                cli_command_spec::check_attempt_budget(&current_req)
            } else {
                Ok(())
            };
            budget.and_then(|()| {
                executor.execute_with_handoff(&current_req, Some(store), Some(&ctx.policy), handoff)
            })
        };
        let exec_res = if is_cloud_candidate {
            raw_res.and_then(|out| {
                if out.reply.trim().is_empty() {
                    Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
                } else {
                    Ok(out)
                }
            })
        } else {
            raw_res
        };
        let attempt_elapsed_ms = elapsed_millis_u64(attempt_started);

        let steered = exec_res.is_err() && cli_prompt_runner::live::was_steered(trace_pid);
        match exec_res {
            Ok(out) => {
                if is_forbidden_model(&out.model) {
                    let rec = PromptAttemptRecord {
                        attempt: attempt_num,
                        provider: out.provider,
                        model: Some(out.model),
                        status: "failed",
                        failure_reason: Some("forbidden_model".to_owned()),
                        elapsed_ms: attempt_elapsed_ms,
                    };
                    if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                        store.record_attempt(pid, rec.clone());
                        store.defer_terminal(pid, false);
                        store.push_event(
                            pid,
                            PromptTraceEvent::new(
                                "error",
                                "Error",
                                "forbidden_model",
                                "error",
                                elapsed_millis_u64(total_started),
                            ),
                        );
                    }
                    attempts.push(rec);
                    return Err(AutoFallbackFailure {
                        attempts,
                        error: PromptError::ForbiddenModel("forbidden model".into()),
                        no_eligible_provider: false,
                    });
                }
                let rec = PromptAttemptRecord {
                    attempt: attempt_num,
                    provider: out.provider.clone(),
                    model: Some(out.model.clone()),
                    status: "ok",
                    failure_reason: None,
                    elapsed_ms: attempt_elapsed_ms,
                };
                if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                    store.record_attempt(pid, rec.clone());
                    if attempt_num > 1 {
                        store.push_event(
                            pid,
                            PromptTraceEvent::new(
                                "status",
                                &format!("Fallback succeeded ({})", out.provider),
                                &format!(
                                    "attempt {} succeeded with {}/{}",
                                    attempt_num, out.provider, out.model
                                ),
                                "ok",
                                elapsed_millis_u64(total_started),
                            ),
                        );
                    }
                    store.defer_terminal(pid, false);
                    store.push_event(
                        pid,
                        PromptTraceEvent::new(
                            "done",
                            "Done",
                            &out.reply,
                            "ok",
                            elapsed_millis_u64(total_started),
                        ),
                    );
                }
                attempts.push(rec);
                return Ok(AutoFallbackSuccess {
                    output: out,
                    attempts,
                });
            }
            // A tool denial must not be retried through a different provider.
            Err(err) if matches!(&err, PromptError::ForbiddenModel(_))
                || matches!(&err, PromptError::InvalidInput(code)
                    if code != "protected_context_too_large")
                || matches!(&err, PromptError::Backend(code) if code == AGY_NEEDS_PERMISSION)
                || steered =>
            {
                let err = if steered {
                    PromptError::Backend(BackendFailure::SteeredTurnFailed.reason().to_owned())
                } else {
                    err
                };
                let reason = retry_trace_detail(&err);
                let rec = PromptAttemptRecord {
                    attempt: attempt_num,
                    provider: current_req.provider.clone(),
                    model: current_req.model.clone(),
                    status: "failed",
                    failure_reason: Some(reason.clone()),
                    elapsed_ms: attempt_elapsed_ms,
                };
                if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                    store.record_attempt(pid, rec.clone());
                    store.defer_terminal(pid, false);
                    store.push_event(
                        pid,
                        PromptTraceEvent::new(
                            "error",
                            "Error",
                            &reason,
                            "error",
                            elapsed_millis_u64(total_started),
                        ),
                    );
                }
                attempts.push(rec);
                return Err(AutoFallbackFailure {
                    attempts,
                    error: err,
                    no_eligible_provider: false,
                });
            }
            Err(err) => {
                let scrubbed_reason = retry_trace_detail(&err);
                let rec = PromptAttemptRecord {
                    attempt: attempt_num,
                    provider: current_req.provider.clone(),
                    model: current_req.model.clone(),
                    status: "failed",
                    failure_reason: Some(scrubbed_reason.clone()),
                    elapsed_ms: attempt_elapsed_ms,
                };
                if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                    store.record_attempt(pid, rec.clone());
                }
                attempts.push(rec);
                let oversized = matches!(&err, PromptError::InvalidInput(code) if code == "protected_context_too_large");
                capacity_refused |= oversized;
                last_err = Some(err.clone());
                only_unavailable &= matches!(err, PromptError::Unavailable(_));
                if !store.replay_safe(pid)
                    || (ctx.scheduled_auto && !oversized && !schedule_can_fail_over(&err))
                {
                    break;
                }

                if current_req.provider == "auto" {
                    tried_loopback = true;
                    disable_provider_in_map(&mut remaining_providers, "bonsai");
                } else {
                    if ctx.policy.ml_isolation()
                        && crate::dispatch_eval::ml_isolation::is_claude_identifier(&current_req.provider)
                    {
                        // A declined Claude attempt invalidates the whole family for this replay.
                        disable_provider_in_map(&mut remaining_providers, "claude");
                        ctx.task_rule = Some(crate::auto_task_routing::ml_retry_rule(ctx.task_rule.as_ref()));
                        attempt_limit = attempt_num + 3;
                    } else if matches!(err, PromptError::QuotaExhausted(_) | PromptError::ProviderOutage(_))
                        || !ctx.task_rule.as_mut().is_some_and(|rule| {
                            current_req.model.as_deref().is_some_and(|id| rule.skip_attempted_model(id))
                        })
                    {
                        disable_provider_in_map(&mut remaining_providers, &current_req.provider);
                    }
                }

                if attempt_num >= attempt_limit {
                    break;
                }

                let current_is_cloud =
                    AutoRouteTier::from_provider(&current_req.provider) == AutoRouteTier::Cloud;
                let retry_model = if oversized { None } else { loopback_model_override(&ctx.requested_model) };
                // Once cloud refuses on capacity, retries stay strictly within cloud.
                cloud_capacity |= current_is_cloud && oversized;
                let cloud_first = cloud_capacity || (current_is_cloud && match &err {
                    PromptError::QuotaExhausted(_) | PromptError::ProviderOutage(_) => true,
                    PromptError::Backend(raw) => BackendFailure::classify(raw).permits_cloud_to_loopback_retry(),
                    _ => false,
                });
                if cloud_first {
                    disable_provider_in_map(&mut remaining_providers, "bonsai");
                }
                if cloud_capacity {
                    disable_provider_in_map(&mut remaining_providers, "colab");
                }
                let should_try_loopback_now = !cloud_capacity && !cloud_first && !tried_loopback
                    && !ctx.has_image
                    && !ctx.policy.requirements.requires_raw_media
                    && ctx.local_auto_fallback
                    && !ctx.policy.is_high_risk
                    && ctx.task_rule.is_none()
                    && (ctx.policy.allows_tier(AutoRouteTier::Local)
                        || ctx.policy.allows_tier(AutoRouteTier::Colab))
                    && (oversized || err.permits_loopback_retry(current_is_cloud, true))
                    && executor.loopback_retry_available(&ctx.policy, retry_model.as_deref());

                // Both vision and text retries use the new route's admitted effort.
                // Keep a requested model only when it can also serve that level.
                let cloud_retry = |provider: String, model: String, level: EffortLevel| {
                    let effort = level.as_str();
                    let selected = model_for_fallback_provider(
                        &provider, Some(model.clone()), ctx.requested_model.as_deref(),
                    ).filter(|id| {
                        id == &model || supported_thread_effort(
                            Some(effort), Some(id), &provider, &remaining_providers,
                        ).is_some()
                    }).unwrap_or(model);
                    (provider, Some(selected), Some(effort.to_owned()), false)
                };
                let next_candidate: Option<(String, Option<String>, Option<String>, bool)> =
                    if should_try_loopback_now {
                        tried_loopback = true;
                        Some((
                            "auto".to_owned(),
                            retry_model,
                            current_req.effort.clone(),
                            true,
                        ))
                    } else if ctx.has_image {
                        match select_vision_candidate_from_map(
                            &ctx.status,
                            &remaining_providers,
                            Some(executor),
                            &ctx.policy,
                            ctx.cloud_risk,
                            ctx.toggles.as_ref(),
                            ctx.now,
                        ) {
                            Ok(route) => Some(cloud_retry(route.provider, route.model, route.effort)),
                            Err(PromptError::ForbiddenModel(msg)) => {
                                last_err = Some(PromptError::ForbiddenModel(msg));
                                None
                            }
                            Err(_) => None,
                        }
                    } else {
                        let mut picked: Option<(String, Option<String>, Option<String>, bool)> =
                            None;
                        // A resolved rule owns the tier for the whole retry chain.
                        // Reclassifying after exhaustion can promote a Light task to Sol.
                        if let Some(ref rule) = ctx.task_rule {
                            if let Ok(route) = select_task_route_from_providers(
                                &Snapshot { status: &ctx.status, providers: &remaining_providers },
                                rule,
                                Some(&ctx.policy),
                                ctx.toggles.as_ref(),
                                true,
                                false,
                                ctx.now,
                            ) {
                                picked = Some((
                                    route.provider,
                                    Some(route.model),
                                    Some(route.effort.as_str().to_owned()),
                                    false,
                                ));
                            }
                        } else if ctx.policy.allows_tier(AutoRouteTier::Cloud) {
                            match select_cloud_candidate(
                                &ctx.status,
                                &remaining_providers,
                                ctx.cloud_risk,
                                Some(&ctx.policy),
                                ctx.toggles.as_ref(),
                                tried_loopback || cloud_capacity,
                                ctx.now,
                            ) {
                                Ok(route) => {
                                    picked = Some(cloud_retry(
                                        route.provider.as_str().into(), route.model, route.effort,
                                    ));
                                }
                                Err("forbidden_model") => {
                                    last_err = Some(PromptError::ForbiddenModel(
                                        "forbidden model".into(),
                                    ));
                                }
                                Err(_) => {}
                            }
                        }
                        if picked.is_none() && ctx.task_rule.is_none() && !cloud_capacity
                            && !matches!(last_err, Some(PromptError::ForbiddenModel(_)))
                            && !tried_loopback
                            && !ctx.policy.requirements.requires_raw_media
                            && ctx.local_auto_fallback
                            && executor.loopback_retry_available(&ctx.policy, retry_model.as_deref())
                            && !ctx.policy.is_high_risk
                            && (ctx.policy.allows_tier(AutoRouteTier::Local)
                                || ctx.policy.allows_tier(AutoRouteTier::Colab))
                        {
                            tried_loopback = true;
                            picked = Some((
                                "auto".to_owned(),
                                retry_model,
                                current_req.effort.clone(),
                                true,
                            ));
                        }
                        no_eligible_provider = picked.is_none()
                            && (only_local_attempts || ctx.scheduled_auto)
                            && only_unavailable
                            && matches!(last_err, Some(PromptError::Unavailable(_)));
                        picked
                    };

                if let Some((next_provider, next_model, next_effort, via_loopback)) = next_candidate
                {
                    if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
                        let title = if via_loopback {
                            "Retrying via loopback".to_owned()
                        } else {
                            format!("Fallback to {next_provider}")
                        };
                        let detail = format!(
                            "attempt {} ({}) failed: {}; trying {}",
                            attempt_num,
                            format_candidate_label(
                                &current_req.provider,
                                current_req.model.as_deref()
                            ),
                            scrubbed_reason,
                            format_candidate_label(&next_provider, next_model.as_deref()),
                        );
                        store.push_event(
                            pid,
                            PromptTraceEvent::new(
                                "status",
                                &title,
                                &detail,
                                "running",
                                elapsed_millis_u64(total_started),
                            ),
                        );
                    }
                    let agy = matches!(next_provider.as_str(), "gemini" | "antigravity" | "agy");
                    let model = next_model.as_deref().or(agy.then_some(AGY_DEFAULT_MODEL));
                    let next_effort = supported_thread_effort(
                        ctx.thread_effort.as_deref(),
                        model,
                        &next_provider,
                        &remaining_providers,
                    )
                    .or_else(|| supported_thread_effort(
                        next_effort.as_deref(), model, &next_provider, &remaining_providers,
                    ));
                    let effort = match next_provider.as_str() {
                        _ if next_model.as_deref()==Some("gemini-pro-orchestrator-neon") => None,
                        _ if agy => fw_core::direct_cli_runner::agy_effort(
                            next_model.as_deref().unwrap_or(AGY_DEFAULT_MODEL),
                            normalize_agy_effort(next_effort.as_deref()).or_else(|| {
                                let tier = ctx.task_rule.as_ref().map_or(TaskTier::Standard, |r|r.tier);
                                crate::dispatch_eval::effort_matrix::target(next_model.as_deref()?,tier).map(|e|e.as_str())
                            }),
                        ).map(str::to_owned),
                        _ => next_effort.filter(|level| {
                            request_validation::model_effort(next_model.as_deref(), level)
                        }),
                    };
                    current_req = ResolvedPromptRequest {
                        provider: next_provider,
                        model: next_model,
                        effort,
                        ..initial_request.clone()
                    };
                } else {
                    break;
                }
            }
        }
    }

    let final_err = if matches!(last_err, Some(PromptError::ForbiddenModel(_))) {
        last_err.expect("forbidden model checked")
    } else if capacity_refused && matches!(last_err, Some(PromptError::Unavailable(_) | PromptError::InvalidInput(_))) {
        PromptError::InvalidInput("protected_context_too_large".into())
    } else if ctx.has_image {
        vision_unavailable()
    } else {
        last_err.unwrap_or_else(|| PromptError::Unavailable("no eligible provider".into()))
    };
    if let (Some(store), Some(pid)) = (trace_store, trace_pid) {
        store.defer_terminal(pid, false);
        store.push_event(
            pid,
            PromptTraceEvent::new(
                "error",
                "Error",
                &retry_trace_detail(&final_err),
                "error",
                elapsed_millis_u64(total_started),
            ),
        );
    }
    Err(AutoFallbackFailure {
        error: final_err,
        attempts,
        no_eligible_provider,
    })
}
