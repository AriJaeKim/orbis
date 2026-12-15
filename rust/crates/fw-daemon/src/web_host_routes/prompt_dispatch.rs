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
    let started = Instant::now();
    turn.dispatched = true;
    let (exec_result, exec_attempts): (
        Result<PromptExecutionOutput, PromptError>,
        Vec<PromptAttemptRecord>,
    ) = if let Some(policy) = auto_route_policy {
        let fallback_ctx = AutoFallbackContext {
            status: snap.status.clone(),
            providers: snap.providers.clone(),
            policy: policy.clone(),
            cloud_risk,
            has_image,
            local_auto_fallback,
            requested_model,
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
    } else if let Some((local, fallback)) = config
        .and_then(|cfg| cfg.scheduled_compute.as_ref())
        .and_then(|turn| turn.loopback.as_ref())
    {
        // Retry within this recorded turn, keeping the same project, history, steers and rules.
        let result = local.execute_via_loopback_with_policy(resolved, None, None);
        let retry = match &result {
            Ok(out) => out.reply.trim().is_empty(),
            Err(PromptError::InvalidInput(_) | PromptError::ForbiddenModel(_)) => false,
            Err(_) => true,
        };
        if retry
            && !thread_prompt_interrupted()
            && let Some(route) = fallback
        {
            let name = route.provider.as_str();
            if !crate::managed::allows(managed, name)
                || toggle_unavailable
                || !orchestrator
                    && endpoint_is_held(snap.status, snap.providers, toggle_state.as_ref(), name)
                || assignment
                    .is_some_and(|ids| !crate::threads::project_assignment::permits(ids, name))
            {
                (
                    Err(PromptError::Unavailable(
                        "project_provider_unavailable".into(),
                    )),
                    Vec::new(),
                )
            } else {
                resolved.provider = name.into();
                resolved.model = Some(route.model.clone());
                resolved.effort = Some(route.effort.as_str().into());
                (
                    executor.execute_with_trace(resolved, trace_store),
                    Vec::new(),
                )
            }
        } else if result.as_ref().is_ok_and(|out| out.reply.trim().is_empty()) {
            (
                Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into())),
                Vec::new(),
            )
        } else {
            (result, Vec::new())
        }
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
