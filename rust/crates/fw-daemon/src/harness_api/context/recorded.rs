use super::*;

pub(super) fn snapshot_covers(
    v: &crate::threads::bookmark::VerifiedBookmark,
    snapshot: Option<&crate::threads::ThreadMessage>,
) -> bool {
    snapshot.is_some_and(|m| {
        v.bookmark.message_id.as_ref() == Some(&m.id)
            && v.bookmark.summary == m.content
            && v.is_summary_only()
    })
}

/// Propagate the restriction before either inline selection or worker placement.
pub(crate) fn recorded_ml_context(
    store: &ThreadStore,
    thread: &ThreadRecord,
) -> Result<bool, Response> {
    let policy = store.context_policy().map_err(|_| error(500, "context_policy_unavailable"))?;
    let (profile, effective, verified) = lifecycle::load(store, thread, &policy)?;
    if profile.bindings.ml_claude_excluded == Some(true) {
        return Ok(true);
    }
    let (history, active) = thread.verified_history().map_err(|_| error(409, "invalid_handoff"))?;
    if active && history.first().is_some_and(|m| {
        crate::dispatch_eval::ml_isolation::handoff_has_ml(&m.content, m.is_handoff_snapshot())
    }) {
        return Ok(true);
    }
    // The short web history can omit retained pins and system instructions.
    if retained_before_clear(thread, history.len(), true)
        .chain(history.iter().skip(usize::from(active)))
        .any(|m| (m.role == "system" || (pinned(m) && matches!(m.role.as_str(), "user" | "assistant")))
            && crate::dispatch_eval::ml_isolation::marker(&redact_text(&m.content)))
    {
        return Ok(true);
    }
    let Some(v) = verified.as_ref().filter(|_| effective.auto_restore_enabled
        && crate::threads::bookmark::bookmark_restore_state(&profile, verified.as_ref()).needs_restore)
    else {
        return Ok(false);
    };
    // A matching clear replays just the summary, without the bundle's thread key.
    Ok(if active && snapshot_covers(v, history.first()) {
        false // Already inspected above with the audited snapshot provenance.
    } else {
        crate::dispatch_eval::ml_isolation::marker(&v.prompt_context())
    })
}

/// Apply the same policy to recorded web prompts before appending the current user turn.
#[allow(
    clippy::too_many_arguments,
    reason = "prompt routes outside this module pass each history input separately"
)]
pub(crate) fn recorded_history(
    store: &ThreadStore,
    thread: &ThreadRecord,
    request: &crate::web_host_routes::ResolvedPromptRequest,
    raw_prompt: &str,
    frozen_bytes: Option<usize>,
    defer_window: bool,
    interactive_pin: bool,
    ml_isolation_override: Option<bool>,
    pending: &mut Option<Pending>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<(Vec<ChatMessage>, u64)>, Response> {
    let policy = store
        .context_policy()
        .map_err(|_| error(500, "context_policy_unavailable"))?;
    let history_epochs = frozen_bytes.is_some();
    let frozen_bytes = frozen_bytes.unwrap_or_default();
    let mut history_budget =
        crate::web_host_routes::MAX_CLI_HISTORY_BYTES.saturating_sub(frozen_bytes);
    let (profile, effective, verified) = lifecycle::load(store, thread, &policy)?;
    {
        let (history, active) = thread
            .verified_history()
            .map_err(|_| error(409, "invalid_handoff"))?;
        if !active
            && !(effective.auto_restore_enabled && crate::threads::bookmark::bookmark_restore_state(&profile, verified.as_ref()).needs_restore)
            && ((!effective.auto_clear_enabled && !effective.auto_compact_enabled)
                || history.is_empty())
            // Short web history can omit protected messages. Rebuild from storage
            // for pins and system instructions even when lifecycle actions are off.
            && !history.iter().any(|m| pinned(m) || m.role == "system")
            && !history.iter().any(receipts::is_output)
            && !raw_prompt.starts_with("/receipt ")
        {
            // The short-history path skips assembly, but must still reject a corrupt registry.
            store.registry.list().map_err(|_| error(503, "registry_unavailable"))?;
            return Ok(None);
        }
        // Reserve the verified manual handoff (at most MAX_SUMMARY_BYTES) separately
        // so recent turns still fit. CLI formatting still bounds the final argv.
        if active && !history[0].is_handoff_snapshot() {
            history_budget += history[0].content.len();
        }
    }
    if request.project.as_deref() != thread.project_id.as_deref()
        && thread.messages.iter().any(receipts::is_output)
    {
        return Err(error(403, "tool_output_forbidden"));
    }
    let input = PromptBody {
        prompt: raw_prompt.into(),
        // Delay capacity selection without changing project authorization.
        target: if defer_window { "auto".into() } else { request.provider.clone() },
        recorded_web: true,
        history_epochs,
        interactive_pin,
        ml_isolation_override,
        frozen_tokens: (frozen_bytes as u64).div_ceil(crate::handoff_budget::BYTES_PER_TOKEN),
        model: match request.model.as_deref().unwrap_or(&thread.model) {
            m if matches!(request.provider.as_str(), "agy" | "gemini" | "antigravity")
                && (m.is_empty() || m.eq_ignore_ascii_case("auto")) =>
                crate::web_host_routes::AGY_DEFAULT_MODEL.into(),
            model => model.into(),
        },
        effort: request
            .effort
            .as_deref()
            .and_then(|v| serde_json::from_value(json!(v)).ok()),
        ..Default::default()
    };
    let mut assembly = assemble_for_provider(
        thread,
        None,
        request.prompt.clone(),
        history_budget + request.prompt.len(),
        &input,
        &policy,
        store,
        now,
        &request.provider,
    )?;
    assembly.messages.pop();
    if let Some(plan) = assembly.clear {
        *pending = Some(Pending::Clear(Box::new(plan)));
    } else {
        *pending = assembly.projection;
    }
    Ok(Some((assembly.messages, assembly.window_tokens)))
}
