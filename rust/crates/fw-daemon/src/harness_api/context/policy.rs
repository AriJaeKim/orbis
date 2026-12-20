use super::*;

pub(in crate::harness_api) fn resolve_policy(
    policy: &ContextPolicy,
    input: &PromptBody,
    protected_history: bool,
    registry: &crate::model_registry::ModelRegistry,
) -> Result<(ContextPolicy, u64), Response> {
    let provider = crate::web_host_routes::context_provider(&input.target, &input.model);
    let profile = (policy.auto_compact_enabled || policy.auto_clear_enabled
        || policy.auto_restore_enabled || protected_history)
        .then(|| registry.list())
        .transpose()
        .map_err(|_| error(503, "registry_unavailable"))?
        .and_then(|models| {
            models.into_iter()
                .find(|m| m.provider_id == provider && m.model_id == input.model)
        });
    let registered = profile.as_ref().and_then(|m| m.capabilities.context_window_tokens);
    let capacity = match (input.model_max_tokens, registered) {
        (Some(requested), Some(limit)) => requested.min(limit),
        (Some(limit), None) | (None, Some(limit)) => limit,
        _ => crate::handoff_budget::DEFAULT_CONTEXT_WINDOW,
    };
    let mut effective =
        policy.effective_for_context(Some(&input.model), input.task, input.effort, capacity);
    if effective.auto_compact_enabled
        && effective.auto_compact_threshold_tokens.is_none()
        && effective.auto_compact_threshold_pct == DEFAULT_AUTO_COMPACT_THRESHOLD_PCT
        && effective.context_window_k_tokens.is_none()
        && effective.auto_select_window != Some(false)
        && let Some(limit) =
            profile.and_then(|m| m.efficiency_profile.recommended_compact_threshold_tokens)
        && (MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&limit)
        && limit <= capacity
        && (!matches!(effective.auto_clear_trigger, AutoClearTrigger::At95PctFull)
            || u128::from(limit) * 100
                < u128::from(capacity) * u128::from(AUTO_CLEAR_AT_95_THRESHOLD_PCT))
        && effective
            .auto_clear_threshold_tokens
            .is_none_or(|clear| limit < clear)
        && effective
            .auto_clear_threshold_pct
            .is_none_or(|pct| u128::from(limit) * 100 < u128::from(capacity) * u128::from(pct))
    {
        effective.auto_compact_threshold_tokens = Some(limit);
    }
    Ok((effective, capacity))
}
