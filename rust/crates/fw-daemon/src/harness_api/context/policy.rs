use super::*;

pub(in crate::harness_api) fn resolve_policy(
    policy: &ContextPolicy,
    input: &PromptBody,
    registry: &crate::model_registry::ModelRegistry,
) -> Result<(ContextPolicy, u64), Response> {
    resolve_model_policy(
        policy,
        (&input.target, &input.model),
        input.model_max_tokens,
        input.task,
        input.effort,
        registry,
    )
}

/// The policy and window the prompt path evaluates for a `(target, model)` pair.
pub(crate) fn resolve_model_policy(
    policy: &ContextPolicy,
    (target, model): (&str, &str),
    model_max_tokens: Option<u64>,
    task: Option<crate::context_policy::ContextTaskKind>,
    effort: Option<crate::context_policy::ContextEffort>,
    registry: &crate::model_registry::ModelRegistry,
) -> Result<(ContextPolicy, u64), Response> {
    let provider = crate::web_host_routes::context_provider(target, model);
    let profile = registry.list()
        .map_err(|_| error(503, "registry_unavailable"))?
        .into_iter()
        .find(|m| m.provider_id == provider && m.model_id == model);
    let registered = profile.as_ref().and_then(|m| m.capabilities.context_window_tokens);
    let capacity = match (model_max_tokens, registered) {
        (Some(requested), Some(limit)) => requested.min(limit),
        (Some(limit), None) | (None, Some(limit)) => limit,
        _ => crate::handoff_budget::DEFAULT_CONTEXT_WINDOW,
    };
    let mut effective = policy.effective_for_context(Some(model), task, effort, capacity);
    if effective.auto_compact_enabled
        && effective.auto_compact_threshold_tokens.is_none()
        && effective.auto_compact_threshold_pct == DEFAULT_AUTO_COMPACT_THRESHOLD_PCT
        && effective.context_window_k_tokens.is_none()
        && effective.auto_select_window != Some(false)
        && let Some(limit) =
            profile.and_then(|m| m.efficiency_profile.recommended_compact_threshold_tokens)
        && (MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&limit)
        && limit < capacity
        && effective
            .auto_clear_threshold_tokens
            .is_none_or(|clear| clear.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) <= limit)
        && effective
            .auto_clear_threshold_pct
            .is_none_or(|pct| u128::from(limit) * 100 > u128::from(capacity) * u128::from(pct))
    {
        effective.auto_compact_threshold_tokens = Some(limit);
    }
    Ok((effective, capacity))
}
