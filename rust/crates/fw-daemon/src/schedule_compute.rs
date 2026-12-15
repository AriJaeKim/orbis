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

const ASTRA_MODEL: &str = "gpt-6.3-astra";

impl PromptExecutorScheduleDispatcher {
    pub(super) fn dispatch_compute(
        &self,
        run: &DueScheduleRun,
        mut request: ResolvedPromptRequest,
        mut context: ComputeContext,
        is_orchestrator: bool,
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
        let ram_used_pct = memory.map(|m| m.used_percent.floor() as u8);
        let mut skip_qwen = ram_used_pct.is_none_or(|p| p >= LOCAL_RAM_CEILING_PCT);
        let mut skip_colab = false;
        // A retry permanently excludes one endpoint from this occurrence.
        loop {
            let enabled = |name: &str| {
                crate::threads::project_assignment::permits(&assigned, name)
                    && !endpoint_is_held(&status, &providers, None, name)
                    && provider_name_aliases(name).iter().all(|key| {
                        providers[*key]["enabled"] != false && providers[*key]["available"] != false
                    })
            };
            let local = match &self.executor {
                SchedulePromptExecutor::Harness(exec)
                    if context.permits_loopback() && exec.supports_local_auto_fallback() =>
                {
                    exec.preferred_text_delegate(&policy, |name| {
                        enabled(name)
                            && match name {
                                LOCAL_PROVIDER_QWEN4 => !skip_qwen,
                                COLAB_PROVIDER => !skip_colab && exec.colab_checker.is_some(),
                                _ => false,
                            }
                    })
                }
                _ => None,
            };
            let endpoint = local.as_ref().map(|(name, _, _)| *name);
            // Use the same fresh meters, hold, host, cap and reserve checks as
            // other CLI dispatches. Astra needs Codex itself to be eligible.
            let cloud = evaluate_for_tier(
                &DispatchEvalRequest {
                    task_kind: if context.blind_review {
                        TaskKind::BlindReview
                    } else {
                        TaskKind::Implementation
                    },
                    risk_level: RiskLevel::Medium,
                    scope_size: Some(ScopeSize::Medium),
                    author_provider: context.author_provider,
                    touched_paths: None,
                },
                &status,
                &providers,
                memory,
                now,
                TierSelection {
                    tier: Some(ModelTier::MidWeight),
                    policy: Some(&policy),
                },
                |kind| {
                    SCHEDULE_TOOL_CAPABLE_PROVIDERS.contains(&kind)
                        && policy.allows_endpoint(kind.as_str())
                        && enabled(kind.as_str())
                },
            );
            if context.blind_review && context.author_provider.is_none() {
                return Err(cloud.reason);
            }
            let fast = match (cloud.provider, cloud.model, cloud.effort) {
                (Some(provider), Some(model), Some(effort)) if cloud.allowed => {
                    Some(FallbackRoute {
                        provider,
                        model,
                        effort,
                    })
                }
                _ => None,
            };
            let decision = evaluate(ComputeInput {
                context,
                ram_used_pct,
                qwen_ready: endpoint == Some(LOCAL_PROVIDER_QWEN4),
                colab_ready: endpoint == Some(COLAB_PROVIDER),
                fast_cloud_ready: fast.is_some(),
                astra_ready: cloud
                    .considered_providers
                    .iter()
                    .any(|c| c.provider == ProviderKind::Codex && c.eligible)
                    && policy.is_candidate_capable("codex", ASTRA_MODEL),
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
                ComputeDecision::Astra(reason) => {
                    request.provider = ProviderKind::Codex.as_str().into();
                    request.model = Some(ASTRA_MODEL.into());
                    request.effort = Some(
                        match reason {
                            Trigger::PreStall => EffortLevel::Low,
                            _ => EffortLevel::High,
                        }
                        .as_str()
                        .into(),
                    );
                }
                ComputeDecision::NoProvider => return Err(NO_TOOL_CAPABLE_PROVIDER.into()),
                ComputeDecision::AstraUnavailable(_) => return Err("astra_unavailable".into()),
                ComputeDecision::ReplanRequired => return Err("replan_required".into()),
            }
            if run.execution_mode != ExecutionMode::Direct {
                return routes.ok_or("schedule_routes_unavailable")?.dispatch(
                    run,
                    &request,
                    true,
                    is_orchestrator,
                    local.map(|(_, exec, _)| (exec, fast)),
                    &Snapshot {
                        status: &status,
                        providers: &providers,
                    },
                );
            }
            let result = if let Some((_, exec, _)) = local {
                exec.execute_via_loopback_with_policy(&request, Some(&policy), None)
            } else {
                self.executor.execute(&request)
            };
            match result {
                Ok(out) if !out.reply.trim().is_empty() => {
                    return Ok(run.routing.provider_reply(&out.provider, &out.model, &out.reply));
                }
                Err(PromptError::Unavailable(ref msg))
                    if decision == ComputeDecision::FastCloud && msg == "cli_not_found" =>
                {
                    disable_provider_in_map(&mut providers, &request.provider);
                }
                Err(err @ (PromptError::InvalidInput(_) | PromptError::ForbiddenModel(_))) => {
                    return Err(err.to_string());
                }
                _ if endpoint == Some(LOCAL_PROVIDER_QWEN4) => skip_qwen = true,
                _ if endpoint == Some(COLAB_PROVIDER) => skip_colab = true,
                Err(err) => return Err(err.to_string()),
                Ok(_) => return Err(CLI_EMPTY_OUTPUT.into()),
            }
        }
    }
}
