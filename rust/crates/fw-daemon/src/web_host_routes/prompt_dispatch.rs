//! Execute the selected provider and enforce admission constraints on fallback.

use super::*;

use fw_core::managed_policy::ManagedPolicy;

pub(super) struct Dispatch<'a> {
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

pub(super) fn dispatch(
    dispatch: Dispatch<'_>,
    resolved: &mut ResolvedPromptRequest,
    auto_route_policy: Option<&AutoRoutePolicy>,
    services: PromptServices<'_>,
    turn: &mut PromptTurn<'_>,
) -> Result<Outcome, Response> {
    let PromptServices { config, now, .. } = services;
    let Dispatch {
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
    // An unpinned schedule inherits its thread's first choice. Keep the entire
    // fallback chain inside this turn so recording and execution stay single-shot.
    let scheduled_auto = config.is_some_and(|cfg| cfg.schedule_auto);
    let inherited = (scheduled_auto && auto_route_policy.is_none()).then(|| {
        let mut policy = AutoRoutePolicy::from_stores(
            services.auto_policy, services.provider_eval, &resolved.prompt, &[], now,
        );
        policy.managed = managed.cloned();
        policy
    });
    let started = Instant::now();
    turn.dispatched = true;
    let (exec_result, exec_attempts): (
        Result<PromptExecutionOutput, PromptError>,
        Vec<PromptAttemptRecord>,
    ) = if let Some(policy) = auto_route_policy.or(inherited.as_ref()) {
        let fallback_ctx = AutoFallbackContext {
            status: snap.status.clone(),
            providers: snap.providers.clone(),
            scheduled_auto,
            policy: policy.clone(),
            cloud_risk: if policy.is_high_risk { RiskLevel::High } else { cloud_risk },
            has_image,
            local_auto_fallback: local_auto_fallback && !scheduled_auto,
            requested_model: if scheduled_auto { None } else { requested_model },
            task_rule: configured_rule,
            toggles: toggle_state,
            now,
        };
        match execute_auto_with_fallback(executor, resolved, trace_store, &fallback_ctx) {
            Ok(success) => (Ok(success.output), success.attempts),
            Err(failure) => {
                if failure.no_eligible_cloud_after_loopback && !thread_prompt_interrupted() {
                    return Err(error(503, "no_eligible_provider"));
                }
                (Err(failure.error), Vec::new())
            }
        }
    } else if thread_prompt_interrupted() {
        (
            Err(PromptError::InvalidInput("prompt_interrupted".into())),
            Vec::new(),
        )
    } else if let Some(compute) = config.and_then(|cfg| cfg.scheduled_compute.as_ref()) {
        let attempts = &compute.attempts;
        let mut result = match &attempts.local {
            Some(exec) => exec.execute_loopback(
                resolved, None, None, trace_store, &thread_prompt_interrupted,
            ),
            None => executor.execute_with_trace(resolved, trace_store),
        };
        for route in &attempts.alternatives {
            let retry = result.as_ref().is_err_and(schedule_can_fail_over);
            if !retry || thread_prompt_interrupted() {
                break;
            }
            let name = route.provider.as_str();
            if !schedule_runner::admission::scheduled_allowed(name, managed)
                || toggle_unavailable
                || !orchestrator && endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), name)
                || assignment.is_some_and(|ids| !crate::threads::project_assignment::permits(ids, name))
            {
                continue;
            }
            resolved.provider = name.into();
            resolved.model = Some(route.model.clone());
            resolved.effort = Some(route.effort.as_str().into());
            result = executor.execute_with_trace(resolved, trace_store);
        }
        if result.as_ref().is_ok_and(|out| out.reply.trim().is_empty()) {
            result = Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()));
        }
        (result, Vec::new())
    } else {
        (
            executor.execute_with_trace(resolved, trace_store),
            Vec::new(),
        )
    };
    Ok(Outcome {
        result: exec_result,
        attempts: exec_attempts,
        started,
    })
}
