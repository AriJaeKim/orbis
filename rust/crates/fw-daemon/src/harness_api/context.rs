use super::*;
use crate::context_policy::*;
use crate::threads::{PendingClear, ThreadStore};

pub(super) struct Assembly {
    pub messages: Vec<ChatMessage>,
    pub action: &'static str,
    pub clear: Option<PendingClear>,
}

pub(super) fn resolve_policy(
    policy: &ContextPolicy,
    input: &PromptBody,
    registry: &crate::model_registry::ModelRegistry,
) -> (ContextPolicy, u64) {
    let profile = (policy.auto_compact_enabled || policy.auto_clear_enabled)
        .then(|| {
            registry
                .list()
                .ok()?
                .into_iter()
                .find(|m| m.provider_id == input.target && m.model_id == input.model)
        })
        .flatten();
    let capacity = input
        .model_max_tokens
        .or_else(|| profile.as_ref()?.capabilities.context_window_tokens)
        .unwrap_or(crate::handoff_budget::DEFAULT_CONTEXT_WINDOW);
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
    (effective, capacity)
}

/// Assemble bounded chronological `user`/`assistant` context from one persisted thread.
/// Honors the thread's clear boundary (including its sanitized handoff if it fits),
/// deduplicates the current user message if already appended, and never exceeds `budget_bytes`
/// for assembled history (nor total messages when `system` + `prompt` fit within `budget_bytes`).
pub(super) fn assemble_thread_messages(
    thread: &ThreadRecord,
    system: Option<String>,
    prompt: String,
    budget_bytes: usize,
    input: &PromptBody,
    policy: &ContextPolicy,
    registry: &crate::model_registry::ModelRegistry,
) -> Result<Assembly, Response> {
    let (post_clear, handoff_active) = thread
        .verified_history()
        .map_err(|_| error(409, "invalid_handoff"))?;

    let mut eligible: Vec<_> = post_clear
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            (m.role == "user" || m.role == "assistant")
                && !m.content.is_empty()
                && !m.content.bytes().any(|b| b == 0)
        })
        .map(|(i, m)| {
            let content = if handoff_active && i == 0 {
                redact_text(&m.content)
            } else {
                m.content.clone()
            };
            let message = match m.role.as_str() {
                "user" => ChatMessage::user(content),
                _ => ChatMessage::assistant(content),
            };
            let pinned = m
                .metadata
                .as_ref()
                .and_then(|v| v.get("pinned"))
                .and_then(Value::as_bool)
                == Some(true);
            (message, pinned || (handoff_active && i == 0))
        })
        .collect();

    if eligible
        .last()
        .is_some_and(|(m, _)| m.role == ChatRole::User && m.content == prompt)
    {
        eligible.pop();
    }

    let fixed_bytes = system
        .as_ref()
        .map_or(0, String::len)
        .saturating_add(prompt.len());
    let mut remaining_history_bytes = budget_bytes.saturating_sub(fixed_bytes);

    let (effective, capacity) = resolve_policy(policy, input, registry);
    use crate::handoff_budget::estimate_text_tokens;
    let used = input.used_tokens.unwrap_or_else(|| {
        system.as_deref().map_or(0, estimate_text_tokens)
            + eligible
                .iter()
                .map(|(m, _)| estimate_text_tokens(&m.content))
                .sum::<u64>()
            + estimate_text_tokens(&prompt)
    });
    let now = chrono::Utc::now();
    let idle = chrono::DateTime::parse_from_rfc3339(&thread.updated_at)
        .ok()
        .and_then(|t| u32::try_from(now.signed_duration_since(t).num_minutes()).ok())
        .unwrap_or(0);
    let action = evaluate_context_action_for_tokens(
        &effective,
        used,
        capacity,
        idle,
        input.task_handoff_complete,
        &mut CompactionHysteresis::armed(),
    );
    let mut summary = None;
    let mut clear = None;
    let mut outcome = "hold";
    match action {
        ContextAction::ClearWithHandoff => {
            // Never turn a missing or partial completion into a metadata-only handoff.
            let latest = post_clear
                .iter()
                .skip(usize::from(handoff_active))
                .rev()
                .find(|m| m.role == "assistant");
            if let Some(last) = latest {
                if last.partial || last.content.trim().is_empty() {
                    return Err(error(409, "handoff_unavailable"));
                }
                let plan = thread
                    .plan_clear(&last.content, now)
                    .map_err(|_| error(409, "handoff_unavailable"))?;
                if handoff_active {
                    eligible.remove(0);
                }
                eligible.retain(|(_, protected)| *protected);
                eligible.insert(0, (ChatMessage::assistant(plan.summary.clone()), true));
                clear = Some(plan);
                outcome = "clear_with_handoff";
            } else if eligible.iter().any(|(_, protected)| !protected) {
                return Err(error(409, "handoff_unavailable"));
            }
        }
        ContextAction::Compact => {
            // A threshold hit need not yield a smaller safe summary (e.g. short histories).
            outcome = "compact_skipped";
            let turns: Vec<_> = eligible
                .iter()
                .map(|(msg, pinned)| {
                    vec![CompactionEntry {
                        kind: CompactionEntryKind::Conversation,
                        content: redact_text(&msg.content),
                        pinned: *pinned,
                    }]
                })
                .collect();
            if let Some(result) = compact_context(
                &effective,
                CompactionInput {
                    turns: &turns,
                    used_tokens: Some(used),
                    model_max_tokens: Some(capacity),
                    provider: &input.target,
                    main_model: &input.model,
                    explicit_model: None,
                },
                |_| None,
            ) && let Some(CompactionSummary::Fallback(text)) = result.summary
            {
                eligible = eligible
                    .into_iter()
                    .zip(result.turns)
                    .filter_map(|(msg, turn)| (!turn.is_empty()).then_some(msg))
                    .collect();
                summary = Some(ChatMessage::assistant(text));
            }
        }
        ContextAction::None => {}
    }

    // Reserve protected history before spending the remaining budget on recent messages.
    let mut selected = vec![false; eligible.len()];
    for (index, (msg, protected)) in eligible.iter().enumerate() {
        if *protected && msg.content.len() > remaining_history_bytes {
            return Err(error(400, "protected_context_too_large"));
        }
        if *protected {
            remaining_history_bytes -= msg.content.len();
            selected[index] = true;
        }
    }
    let mut messages = Vec::new();
    if let Some(sys) = system {
        messages.push(ChatMessage::system(sys));
    }
    if let Some(msg) = summary {
        if msg.content.len() > remaining_history_bytes {
            return Err(error(400, "protected_context_too_large"));
        }
        outcome = "compact";
        remaining_history_bytes -= msg.content.len();
        messages.push(msg);
    }
    for (index, (msg, protected)) in eligible.iter().enumerate().rev() {
        if *protected {
            continue;
        }
        if msg.content.len() > remaining_history_bytes {
            break;
        }
        remaining_history_bytes -= msg.content.len();
        selected[index] = true;
    }
    messages.extend(
        eligible
            .into_iter()
            .zip(selected)
            .filter_map(|((msg, _), keep)| keep.then_some(msg)),
    );
    messages.push(ChatMessage::user(prompt));
    Ok(Assembly {
        messages,
        action: outcome,
        clear,
    })
}

/// Apply the same policy to recorded web prompts before appending the current user turn.
pub(crate) fn recorded_history(
    store: &ThreadStore,
    thread: &ThreadRecord,
    request: &crate::web_host_routes::ResolvedPromptRequest,
) -> Result<Option<Vec<ChatMessage>>, Response> {
    let policy = store
        .context_policy()
        .map_err(|_| error(500, "context_policy_unavailable"))?;
    if !policy.auto_clear_enabled && !policy.auto_compact_enabled && thread.clear_events.is_empty()
    {
        thread
            .verified_history()
            .map_err(|_| error(409, "invalid_handoff"))?;
        return Ok(None);
    }
    let input = PromptBody {
        target: request.provider.clone(),
        model: request
            .model
            .clone()
            .unwrap_or_else(|| thread.model.clone()),
        effort: request
            .effort
            .as_deref()
            .and_then(|v| serde_json::from_value(json!(v)).ok()),
        ..Default::default()
    };
    let mut assembly = assemble_thread_messages(
        thread,
        None,
        request.prompt.clone(),
        crate::web_host_routes::MAX_CLI_HISTORY_BYTES + request.prompt.len(),
        &input,
        &policy,
        &store.registry,
    )?;
    assembly.messages.pop();
    if let Some(plan) = assembly.clear {
        store
            .commit_auto_clear(plan)
            .map_err(|_| error(409, "handoff_commit_failed"))?;
    }
    Ok(Some(assembly.messages))
}
