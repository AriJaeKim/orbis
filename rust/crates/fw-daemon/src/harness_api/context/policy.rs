use super::*;

pub(in crate::harness_api) fn resolve_policy(
    policy: &ContextPolicy,
    input: &PromptBody,
    registry: &crate::model_registry::ModelRegistry,
    pending_restore: bool,
) -> Result<(ContextPolicy, u64), Response> {
    let profile = (policy.auto_compact_enabled || policy.auto_clear_enabled || policy.auto_restore_enabled)
        .then(|| match registry.list() {
            Err(_) if !pending_restore => Ok(Vec::new()),
            result => result,
        })
        .transpose()
        .map_err(|_| error(503, "registry_unavailable"))?
        .and_then(|models| {
            models.into_iter()
                .find(|m| m.provider_id == crate::model_registry::catalog_provider(&input.target) && m.model_id == input.model)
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
