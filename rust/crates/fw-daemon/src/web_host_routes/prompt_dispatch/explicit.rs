//! Admission checks for a provider the caller named, with automatic routing off.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn explicit_policy(
    auto: Option<&AutoRoutePolicy>,
    config: Option<&WebHostConfig>,
    toggles: Option<&ToggleState>,
    mut task: DispatchEvalRequest,
    raw_prompt: &str,
    resolved: &ResolvedPromptRequest,
    interactive_pin: bool,
) -> Result<Option<AutoRoutePolicy>, Response> {
    if auto.is_some() || config.is_some_and(|cfg| cfg.schedule_auto) {
        return Ok(None);
    }
    let mut policy = AutoRoutePolicy::default();
    policy.sync_ml_isolation(toggles);
    task.inspect_prompt(raw_prompt);
    policy.task = Some(task);
    check_explicit(&mut policy, resolved, interactive_pin)?;
    Ok(Some(policy))
}

/// Check both the initial context and the final outbound request before any thread write.
pub(in super::super) fn check_explicit(
    policy: &mut AutoRoutePolicy,
    resolved: &ResolvedPromptRequest,
    interactive_pin: bool,
) -> Result<(), Response> {
    resolved.inspect_outbound(policy);
    if policy.excludes_ml_target(&resolved.provider, resolved.model.as_deref()) {
        return Err(error(409, "claude_ml_context_excluded"));
    }
    if policy.claude_ml_context_isolation
        && policy.task.as_ref().is_some_and(DispatchEvalRequest::has_ml_context)
        && !(interactive_pin && crate::runner::targets::ml_model(&resolved.provider).is_some())
        && !crate::runner::targets::ml_target(&resolved.provider, resolved.model.as_deref().unwrap_or_default())
    {
        return Err(error(409, "ml_provider_excluded"));
    }
    Ok(())
}
