//! Build the worker request only for eligible automatic delegations.
use super::*;

pub(super) fn worker_input(
    req: &PromptRequest,
    options: &PromptOptions,
    is_auto: bool,
    state: Option<&ToggleState>,
    services: PromptServices<'_>,
    turn: &PromptTurn<'_>,
) -> Option<Value> {
    let state = state?;
    let settings = state.auto_delegation.as_ref()?;
    let parent = options.thread_id.as_deref()?;
    let host = turn.delegation.as_ref()?;
    let watch = turn.account_watch.is_some();
    let read_only = watch || req.read_only == Some(true);
    if !settings.enabled
        || (!settings.always_delegate && req.target_node.is_none())
        || !is_auto
        || options.delegate_mode == Some("off")
        || (services.config?.scheduled_turn && !watch)
        || (!read_only && req.target_node.is_none() && services.config?.prompt_wake_inbox.has_account_hold(parent))
        || req
            .effort
            .as_deref()
            .is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto"))
        || req.core_id.is_some()
        || !req.attachments.is_empty()
        || req.permission_mode.is_some()
        || req
            .model
            .as_deref()
            .is_some_and(|m| !m.is_empty() && m != "auto")
        || req
            .resolved_model
            .as_deref()
            .is_some_and(|m| !m.is_empty() && m != "auto")
    {
        return None;
    }
    let store = services.auto_policy?;
    let policy = store.load().ok()?;
    // Read-only work doesn't open PRs. All launches still go through admission.
    if policy.auto_delegate_mode == crate::auto_policy::AutoDelegateMode::Off
        || (!read_only && host.at_pr_limit(&policy, state, services.now))
    {
        return None;
    }
    // Placement checks the whole outbound packet. If only older conversation
    // triggers a guard, keep this chat inline instead of asking to delegate it.
    // Never strip history or weaken a worker's launch checks.
    if !read_only && req.task_packet.is_none() && req.touched_paths.is_empty()
        && let Some(history) = req.history.as_ref()
    {
        let protected = |text: &str| {
            policy.classify_prompt(text, &[]).risk_level == crate::auto_policy::RiskLevel::High
                || store.frozen_security_flags().requires_confirmation(text, &[]).unwrap_or(true)
        };
        if !protected(&req.prompt) && history.iter()
            .filter_map(|item| item["content"].as_str()).any(protected)
        {
            return None;
        }
    }
    Some(json!({
        "id":turn.delegate_id, "parent_thread_id":parent, "provider":"auto", "touched_paths":req.touched_paths,
        "touches_ml":req.touches_ml, "prompt_context":req.prompt_context, "task_packet":req.task_packet,
        "permission_mode":if read_only { "read_only" } else { "supervised" },
        "capability_grant":watch.then(|| json!({"read":true})),
        "target_node":req.target_node,
        "task_kind":(watch || req.target_node.is_some()).then_some("research"),
        "text_only":req.read_only == Some(true) && req.target_node.is_none(),
    }))
}
