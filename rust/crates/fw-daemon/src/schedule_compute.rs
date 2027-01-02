//! Resolve a classified schedule once, before console recording or delegate
//! admission. Only text-only work can retry a loopback transport failure.
use super::*;
use crate::auto_router::{LOCAL_PROVIDER_QWEN4, MAX_CONCURRENT_LOCAL_REQUESTS};
use crate::dispatch_eval::{FallbackRoute, ModelTier};
use crate::schedules::{DueScheduleRun, ExecutionMode};
use fw_core::policy_eval::compute::{
    ComputeContext, ComputeDecision, ComputeInput, LOCAL_RAM_CEILING_PCT, REPLAN_STALL_COUNT,
    Trigger, evaluate,
};

use crate::dispatch_eval::ASTRA_MODEL;

impl PromptExecutorScheduleDispatcher {
    pub(super) fn dispatch_compute(
        &self,
        run: &DueScheduleRun,
        mut request: ResolvedPromptRequest,
        mut context: ComputeContext,
        is_orchestrator: bool,
        handoff: &crate::schedules::Handoff,
    ) -> Result<String, String> {
        if context.stall_count >= REPLAN_STALL_COUNT {
            return Err("replan_required".into());
        }
        let (status, mut providers) = self
            .cloud_snapshot
            .as_ref()
            .and_then(|f| f())
            .ok_or("schedule_snapshot_unavailable")?;
        let now = (self.now_fn)();
        let routes = self.routes.get();
        let assigned = if run.execution_mode == ExecutionMode::Direct {
            Vec::new()
        } else {
            routes
                .ok_or("schedule_routes_unavailable")?
                .prepare_compute(run, &mut request)?
        };
        let mut policy = AutoRoutePolicy::from_stores(
            routes.and_then(|r| r.policy.as_ref()),
            routes.and_then(|r| r.eval.as_ref()),
            &request.prompt,
            &[],
            now,
        );
        // Generated hex IDs can begin with "2fa". Classify only the name, task and rules.
        if run.execution_mode != ExecutionMode::Direct {
            crate::http::schedule_dispatch::append_occurrence(&mut request.prompt, &run.occurrence_id);
        }
        let toggles = self.toggles.as_ref().map(ToggleStore::load).transpose();
        let toggle_unavailable = toggles.is_err();
        let toggle_state = toggles.ok().flatten();
        let status = admission::overlay_pacing_status(
            &status,
            toggle_state.as_ref(),
            toggle_unavailable,
        )
        .unwrap_or(status);
        let status = std::sync::Arc::new(status);
        if self.toggles.is_some() || toggle_state.is_some() {
            policy.sync_ml_isolation(toggle_state.as_ref());
        }
        request.inspect_outbound(&mut policy);
        if policy
            .matched_rules
            .iter()
            .any(|r| r == "auto_policy_unavailable")
        {
            return Err("auto_policy_unavailable".into());
        }
        context.high_risk |= policy.is_high_risk;
        policy.max_concurrent_local_requests = policy
            .max_concurrent_local_requests
            .min(MAX_CONCURRENT_LOCAL_REQUESTS);
        let memory = (self.memory_fn)();
        let memory = admission::safe_memory(&status, &providers, memory)?;
        let ram_used_pct = memory.map(|m| m.used_percent.floor() as u8);
        if context.blind_review && context.author_provider.is_none() {
            return Err("missing_author_provider".into());
        }
        let astra_trigger_effort = context.trigger().map(|reason| match reason {
            Trigger::PreStall => EffortLevel::Low,
            _ => EffortLevel::High,
        });
        let mut skip_qwen = ram_used_pct.is_none_or(|p| p >= LOCAL_RAM_CEILING_PCT);
        let mut skip_colab = false;
        let mut last_failure = None;
        // A retry permanently excludes one endpoint from this occurrence.
        loop {
            let enabled = |name: &str| {
                crate::threads::project_assignment::permits(&assigned, name)
                    && admission::scheduled_available(
                        &status,
                        &providers,
                        toggle_state.as_ref(),
                        toggle_unavailable,
                        name,
                        is_orchestrator,
                    )
            };
            let local = match &self.executor {
                SchedulePromptExecutor::Harness(exec)
                    if context.permits_loopback() && exec.supports_local_auto_fallback() =>
                {
                    exec.preferred_text_delegate(&policy, |name, model| {
                        enabled(name)
                            && match name {
                                LOCAL_PROVIDER_QWEN4 => !skip_qwen && crate::dispatch_eval::catalog_allows(
                                    &providers, ProviderKind::Qwen4, model, None,
                                ),
                                COLAB_PROVIDER => !skip_colab && exec.colab_checker.is_some(),
                                _ => false,
                            }
                    })
                }
                _ => None,
            };
            let endpoint = local.as_ref().map(|(name, _, _)| *name);
            // Compute triggers request Astra at a specific effort, independently of
            // which models might serve an ordinary fast-cloud task.
            // The step-down ladder may lower that effort or hold Codex, never raise it. When
            // Astra does not offer the lower effort, the escalation is unavailable.
            let snap = Snapshot { status: &status, providers: &providers };
            let astra_effort = astra_trigger_effort
                .filter(|_| enabled("codex") && policy.allows_endpoint("codex"))
                .and_then(|effort| admission::step_down_route(
                    FallbackRoute {
                        provider: ProviderKind::Codex,
                        model: ASTRA_MODEL.into(),
                        effort,
                    },
                    true,
                    context.high_risk || context.blind_review,
                    true,
                    &snap,
                    toggle_state.as_ref(),
                    &policy,
                    is_orchestrator,
                    now,
                ))
                .map(|route| route.effort)
                .filter(|effort| admission::check_cloud_pin(
                    &snap,
                    ProviderKind::Codex,
                    Some(ASTRA_MODEL),
                    Some(effort.as_str()),
                    &policy,
                    context,
                    is_orchestrator,
                    now,
                ).is_ok());
            let (fast, alternatives) = if astra_trigger_effort.is_some() {
                (None, Vec::new())
            } else {
                let mut cloud = evaluate_for_tier(
                    &admission::request(context, ProviderKind::Codex),
                    &status,
                    &providers,
                    memory,
                    now,
                    TierSelection {
                        is_orchestrator,
                        tier: Some(ModelTier::MidWeight),
                        rule: None,
                        policy: Some(&policy),
                    },
                    |kind| {
                        SCHEDULE_TOOL_CAPABLE_PROVIDERS.contains(&kind)
                            && policy.allows_endpoint(kind.as_str())
                            && enabled(kind.as_str())
                    },
                );
                admission::step_down_auto(
                    &mut cloud, &snap, toggle_state.as_ref(), &policy, is_orchestrator, now,
                );
                let fast = match (cloud.provider, cloud.model, cloud.effort) {
                    (Some(provider), Some(model), Some(effort))
                        if cloud.allowed
                            && crate::dispatch_eval::effort_matrix::offers_level(
                                &providers,
                                provider,
                                &model,
                                Some(effort.as_str()),
                            ) =>
                    {
                        Some(FallbackRoute { provider, model, effort })
                    }
                    _ => None,
                };
                let alternatives = cloud
                    .eligible_fallbacks
                    .into_iter()
                    .filter(|route| {
                        crate::dispatch_eval::effort_matrix::offers_level(
                            &providers,
                            route.provider,
                            &route.model,
                            Some(route.effort.as_str()),
                        )
                    })
                    .collect();
                (fast, alternatives)
            };
            let decision = evaluate(ComputeInput {
                context,
                ram_used_pct,
                qwen_ready: endpoint == Some(LOCAL_PROVIDER_QWEN4),
                colab_ready: endpoint == Some(COLAB_PROVIDER),
                fast_cloud_ready: fast.is_some(),
                astra_ready: astra_effort.is_some(),
            });
            match decision {
                ComputeDecision::LocalQwen | ComputeDecision::Colab => {
                    let (provider, _, model) = local.as_ref().ok_or("loopback_unavailable")?;
                    request.provider = (*provider).into();
                    request.model = Some(model.clone());
                    request.effort = None;
                }
                ComputeDecision::FastCloud => {
                    let route = fast.as_ref().ok_or(NO_TOOL_CAPABLE_PROVIDER)?;
                    request.provider = route.provider.as_str().into();
                    request.model = Some(route.model.clone());
                    request.effort = Some(route.effort.as_str().into());
                }
                ComputeDecision::Astra(_) => {
                    request.provider = ProviderKind::Codex.as_str().into();
                    request.model = Some(ASTRA_MODEL.into());
                    request.effort = Some(astra_effort.ok_or("astra_unavailable")?.as_str().into());
                }
                ComputeDecision::NoProvider => {
                    return Err(last_failure.unwrap_or_else(|| NO_TOOL_CAPABLE_PROVIDER.into()));
                }
                ComputeDecision::AstraUnavailable(_) => return Err("astra_unavailable".into()),
                ComputeDecision::ReplanRequired => return Err("replan_required".into()),
            }
            if run.execution_mode != ExecutionMode::Direct {
                // Reuse only the alternatives admitted at this tier. An Astra
                // trigger must never be downgraded to a fast provider.
                let mut attempts = crate::http::schedule_dispatch::ComputeAttempts::default();
                if !matches!(decision, ComputeDecision::Astra(_)) {
                    attempts.local = local.map(|(_, exec, _)| exec);
                    if attempts.local.is_some() {
                        attempts.alternatives.extend(fast);
                    }
                    attempts.alternatives.extend(alternatives);
                }
                return routes.ok_or("schedule_routes_unavailable")?.dispatch(
                    run,
                    &request,
                    true,
                    is_orchestrator,
                    attempts,
                    &Snapshot {
                        status: &status,
                        providers: &providers,
                    },
                    handoff,
                );
            }
            let result = if let Some((_, exec, _)) = local {
                exec.execute_loopback_with_handoff(
                    &request,
                    Some(&policy),
                    None,
                    None,
                    &thread_prompt_interrupted,
                    &mut || handoff.mark(),
                )
            } else {
                self.executor
                    .execute_with_handoff(&request, &mut || handoff.mark())
            };
            match result {
                Ok(out) if !out.reply.trim().is_empty() => {
                    return Ok(run.routing.provider_reply(&out.provider, &out.model, &out.reply));
                }
                Err(err) if decision == ComputeDecision::FastCloud && schedule_can_fail_over(&err) => {
                    if !matches!(&err, PromptError::Unavailable(m) if m == "cli_not_found") {
                        last_failure = Some(err.to_string());
                    }
                    skip_qwen = true;
                    skip_colab = true;
                    disable_provider_in_map(&mut providers, &request.provider);
                }
                Err(err) if !schedule_can_fail_over(&err) => {
                    return Err(err.to_string());
                }
                Err(_) if endpoint == Some(LOCAL_PROVIDER_QWEN4) => skip_qwen = true,
                Err(_) if endpoint == Some(COLAB_PROVIDER) => skip_colab = true,
                Err(err) => return Err(err.to_string()),
                Ok(_) => return Err(CLI_EMPTY_OUTPUT.into()),
            }
        }
    }
}
