use super::*;
mod lifecycle;
mod receipts;
#[cfg(test)]
mod restore_tests;
use crate::context_policy::*;
use crate::threads::{PendingClear, ThreadStore};
pub(crate) use lifecycle::Pending;

pub(super) struct Assembly {
    pub messages: Vec<ChatMessage>,
    pub action: &'static str,
    pub clear: Option<PendingClear>,
    pub projection: Option<Pending>,
}

pub(super) fn resolve_policy(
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

/// Reserve the immutable system prefix before selecting or compacting history.
pub(super) fn thread_system(
    service: &HarnessService,
    thread: &ThreadRecord,
    input: &PromptBody,
    budget: usize,
) -> Result<Option<String>, Response> {
    let mut system = input.system.clone().unwrap_or_default();
    if thread.id == crate::threads::MAIN_CONSOLE_THREAD_ID {
        crate::web_host_routes::append_workspace_grounding(
            &mut system,
            thread.project_id.as_deref(),
        );
    }
    let core = crate::frozen_context::Core::load(
        service.frozen_context.as_ref(),
        thread.project_id.as_deref(),
    )
    .map_err(|code| error(413, code))?;
    if let Some(prefix) = core.freeze(
        Some(&thread.id),
        crate::frozen_context::generation(thread),
        &input.target,
        Some(&input.model),
    ) {
        if prefix.len() + system.len() + input.prompt.len() > budget {
            return Err(error(400, "protected_context_too_large"));
        }
        system.insert_str(0, &prefix);
    }
    if let Some(store) = service.frozen_context.as_ref() {
        use crate::context_packet::{Audience, Packet};
        let project = thread.project_id.as_deref();
        let prefs = crate::project_memory::Store::new(&store.source.0)
            .preferences(project, Some(&thread.id));
        let block = Packet::new(Audience::Orchestrator, project, Some(&store.source), None)
            .build(&system, 0, &[("routine", &prefs)])
            .map_err(|code| error(413, code))?;
        if system.len() + block.len() + input.prompt.len() > budget {
            return Err(error(400, "protected_context_too_large"));
        }
        system.insert_str(0, &block);
    }
    Ok((!system.is_empty()).then_some(system))
}

/// Assemble bounded chronological `user`/`assistant` context from one persisted thread.
/// Honors the thread's clear boundary (including its sanitized handoff if it fits),
/// deduplicates the current user message if already appended, and never exceeds `budget_bytes`
/// for assembled history (nor total messages when `system` + `prompt` fit within `budget_bytes`).
#[allow(clippy::too_many_arguments)]
pub(super) fn assemble_thread_messages(
    thread: &ThreadRecord,
    system: Option<String>,
    prompt: String,
    budget_bytes: usize,
    input: &PromptBody,
    policy: &ContextPolicy,
    store: &ThreadStore,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Assembly, Response> {
    let (post_clear, handoff_active) = thread
        .verified_history()
        .map_err(|_| error(409, "invalid_handoff"))?;

    // Replay the verified bookmark first, followed by retained pins and newer turns.
    // Never use a pre-clear assistant message as the source for another snapshot.
    let (bookmark, newer) = post_clear.split_at(usize::from(handoff_active));
    let earlier = &thread.messages[..thread.messages.len() - post_clear.len()];
    let mut authorized = false;
    let mut eligible: Vec<_> = bookmark
        .iter()
        .chain(
            earlier.iter().filter(|m| {
                (pinned(m) || (input.recorded_web && m.role == "system"))
                    && !m.is_handoff_snapshot()
            }),
        )
        .chain(newer)
        .enumerate()
        .filter(|(_, m)| {
            // Match ordinary web history without promoting stored messages
            // to system instructions on the native harness endpoint.
            (matches!(m.role.as_str(), "user" | "assistant")
                || (input.recorded_web && m.role == "system"))
                && !m.content.is_empty()
                && (!input.recorded_web || !m.content.trim().is_empty())
        })
        .map(|(i, m)| {
            let protected = pinned(m) || m.role == "system" || (handoff_active && i == 0);
            if m.content.contains('\0') {
                return if protected { Err(error(400, "invalid_history")) } else { Ok(None) };
            }
            let output = receipts::is_output(m).then_some(m);
            let content = if output.is_some() {
                if !authorized {
                    receipts::authorize(store, thread, &input.target)?;
                    authorized = true;
                }
                receipts::inline(thread, m)?
            } else if protected {
                redact_text(&m.content)
            } else {
                m.content.clone()
            };
            let mut message = match m.role.as_str() {
                "system" if crate::frozen_context::reserved(&m.content)
                    || crate::frozen_context::reserved(&content) => {
                    return Err(error(400, "invalid_history"));
                }
                "system" => ChatMessage::system(content),
                "user" => ChatMessage::user(content),
                _ => ChatMessage::assistant(content),
            };
            message.pinned = pinned(m);
            Ok(Some((message, protected, output)))
        })
        .filter_map(Result::transpose)
        .collect::<Result<_, Response>>()?;

    // Count the current prompt once, but retain the complete stored prefix
    // until we know whether a committed projection needs to be replayed.
    let duplicate = eligible
        .last()
        .is_some_and(|(m, _, _)| m.role == ChatRole::User && m.content == prompt);
    let history_len = eligible.len() - usize::from(duplicate);

    let fixed_bytes = system
        .as_ref()
        .map_or(0, String::len)
        .saturating_add(prompt.len());
    let mut remaining_history_bytes = budget_bytes.saturating_sub(fixed_bytes);

    let (profile, inherited, verified) = lifecycle::load(store, thread, policy)?;
    let needs_restore = inherited.auto_restore_enabled &&
        crate::threads::bookmark::bookmark_restore_state(&profile, verified.as_ref()).needs_restore;
    let pending_restore = verified.as_ref().filter(|_| needs_restore);
    let restore_sha = pending_restore.map(|v| v.bookmark.content_sha256.clone());
    // An audited clear can already supply this exact summary. Other bookmarks
    // are a transient protected turn, never part of the compacted log prefix.
    let restore = pending_restore
        .filter(|v| !snapshot_covers(v, bookmark.first()))
        .map(|v| redact_text(&v.prompt_context()));
    if let Some(text) = &restore {
        remaining_history_bytes = remaining_history_bytes.checked_sub(text.len() + usize::from(handoff_active))
            .ok_or_else(|| error(413, "protected_context_too_large"))?;
    }
    let (effective, capacity) = resolve_policy(&inherited, input, &store.registry, needs_restore)?;
    let window = effective.effective_window_tokens(capacity).unwrap_or(capacity).min(capacity);
    use crate::handoff_budget::estimate_text_tokens;
    let restore_tokens = restore.as_deref().map_or(0, estimate_text_tokens);
    let used = input.used_tokens.unwrap_or_else(|| {
        system.as_deref().map_or(0, estimate_text_tokens)
            + input.frozen_tokens
            + eligible[..history_len]
                .iter()
                .map(|(m, _, _)| estimate_text_tokens(&m.content))
                .sum::<u64>()
            + estimate_text_tokens(&prompt)
    }).saturating_add(restore_tokens);
    let idle = chrono::DateTime::parse_from_rfc3339(&thread.updated_at)
        .ok()
        .and_then(|t| u32::try_from(now.signed_duration_since(t).num_minutes()).ok())
        .unwrap_or(0);
    let latest = newer
        .iter()
        .rev()
        .find(|m| m.role == "assistant" && !receipts::is_output(m));
    let prefix_tokens = system.as_deref().map_or(0, estimate_text_tokens)
        + restore_tokens
        + input.frozen_tokens
        + eligible[..history_len]
            .iter()
            .skip(usize::from(handoff_active))
            .filter(|(_, protected, _)| *protected)
            .map(|(msg, _, _)| estimate_text_tokens(&msg.content))
            .sum::<u64>();
    let mid_tool_chain = latest.is_some_and(|m| {
        matches!(
            m.finish_reason.as_deref(),
            Some("tool_calls" | "tool_use" | "function_call")
        )
    });
    let decision = lifecycle::decide(
        input,
        &effective,
        &profile,
        used,
        capacity,
        idle,
        prefix_tokens,
        mid_tool_chain,
        store,
        thread,
        latest.is_some_and(|m| !m.partial && !m.content.trim().is_empty()),
    )?;
    // Do not overwrite an unconsumed bookmark with a second clear.
    let action = if restore_sha.is_some() && decision.action == ContextAction::ClearWithHandoff {
        ContextAction::None
    } else { decision.action };
    let lookup = receipts::lookup(
        thread,
        &input.prompt,
        authorized && effective.auto_compact_enabled && action != ContextAction::ClearWithHandoff,
        now,
    )?;
    if let Some(data) = &lookup {
        remaining_history_bytes = remaining_history_bytes
            .checked_sub(data.content.len())
            .ok_or_else(|| error(413, "receipt_over_budget"))?;
    }
    // Only reconstruct the prefix present when the latch was disarmed.
    // New turns keep their original roles, even after the daemon restarts.
    let replay = profile.projection.as_ref().filter(|p| {
        action == ContextAction::None
            && !decision.rearm
            && !profile.runtime.hysteresis_armed
            && p.handoff_id.as_deref() == thread.clear_events.last().map(|e| e.handoff_message_id.as_str())
            && effective.auto_compact_enabled
    });
    if replay.is_none() {
        eligible.truncate(history_len);
    }
    let mut summary = None;
    let mut clear = None;
    let mut outcome = "hold";
    match action {
        ContextAction::ClearWithHandoff => {
            // Never turn a missing or partial completion into a metadata-only handoff.
            if let Some(last) = latest {
                if last.partial || last.content.trim().is_empty() {
                    return Err(error(409, "handoff_unavailable"));
                }
                let mut plan = thread
                    .plan_clear(&last.content, now)
                    .map_err(|_| error(409, "handoff_unavailable"))?;
                if decision.hard > 0
                    && prefix_tokens + estimate_text_tokens(&plan.summary) >= decision.hard
                {
                    return Err(error(409, "restore_too_large"));
                }
                plan.window_tokens = window;
                plan.expected = Some((profile.revision, Box::new(policy.clone())));
                if handoff_active {
                    eligible.remove(0);
                }
                eligible.retain(|(_, protected, _)| *protected);
                eligible.insert(
                    0,
                    (ChatMessage::assistant(plan.summary.clone()), true, None),
                );
                clear = Some(plan);
                outcome = "clear_with_handoff";
            } else if eligible.iter().any(|(_, protected, _)| !protected) {
                return Err(error(409, "handoff_unavailable"));
            }
        }
        ContextAction::None if replay.is_none() => {}
        ContextAction::Compact | ContextAction::None => {
            if replay.is_none() {
                outcome = "compact_skipped";
            }
            let prefix = replay.map_or(eligible.len(), |p| p.entries);
            let turns: Vec<_> = eligible
                .iter()
                .take(prefix)
                .map(|(msg, pinned, output)| {
                    vec![CompactionEntry {
                        kind: match output {
                            Some(m) => CompactionEntryKind::StoredToolResult {
                                receipt: receipts::receipt(m, now),
                            },
                            None => CompactionEntryKind::Conversation,
                        },
                        content: if output.is_some() {
                            msg.content.clone()
                        } else {
                            redact_text(&msg.content)
                        },
                        pinned: *pinned,
                    }]
                })
                .collect();
            let result = match replay {
                Some(p) => replay_projection(&turns, p.summarized),
                None => compact_deterministically(&turns, used, decision.trigger),
            };
            eligible.truncate(history_len);
            // Stage one may be sufficient, or the fallback may not fit the budget.
            for ((msg, _, _), turn) in eligible.iter_mut().zip(&result.turns) {
                if let Some(entry) = turn.first()
                    && entry.kind == CompactionEntryKind::PrunedToolResult
                {
                    msg.content.clone_from(&entry.content);
                    if replay.is_none() {
                        outcome = "compact";
                    }
                }
            }
            if let Some(CompactionSummary::Fallback(text)) = result.summary {
                summary = Some((ChatMessage::assistant(text), result.turns));
            }
        }
    }

    // Match loopback and Qwen: the frozen prefix and current prompt are outside
    // the history limit. An ordinary system message and a lookup each use a slot.
    let mut messages = Vec::new();
    if let Some(sys) = system {
        messages.push(ChatMessage::system(sys));
    }
    let mut remaining_history_items = crate::web_host_routes::MAX_PROMPT_HISTORY_ITEMS
        - crate::frozen_context::split_cli(&messages).1.len()
        - usize::from(lookup.is_some())
        - usize::from(restore.is_some() && !handoff_active);

    // Reserve protected history before spending either budget on recent messages.
    let mut selected = vec![false; eligible.len()];
    for (index, (msg, protected, _)) in eligible.iter().enumerate() {
        if !protected {
            continue;
        }
        remaining_history_bytes = remaining_history_bytes
            .checked_sub(msg.content.len())
            .ok_or_else(|| error(400, "protected_context_too_large"))?;
        remaining_history_items = remaining_history_items
            .checked_sub(1)
            .ok_or_else(|| error(400, "protected_context_too_large"))?;
        selected[index] = true;
    }
    // A fallback is optional. Never spend the last slots reserved for the
    // compactor's recent turns on a summary of older ones.
    let recent_slots = eligible
        .iter()
        .rev()
        .take(RECENT_PROTECTED_TURNS)
        .filter(|(_, protected, _)| !protected)
        .count();
    let summarized = if let Some((msg, turns)) = summary
        && remaining_history_items > recent_slots
        && msg.content.len() <= remaining_history_bytes
    {
        if replay.is_none() {
            outcome = "compact";
        }
        remaining_history_items -= 1;
        remaining_history_bytes -= msg.content.len();
        messages.push(msg);
        Some(turns)
    } else if replay.is_some_and(|p| p.summarized) {
        // Never expand covered turns back into the request on a tighter budget.
        return Err(error(413, "protected_context_too_large"));
    } else {
        None
    };
    for (index, (msg, protected, _)) in eligible.iter().enumerate().rev() {
        // A replay only covers the original prefix, never later turns.
        if *protected
            || summarized
                .as_ref()
                .is_some_and(|turns| turns.get(index).is_some_and(Vec::is_empty))
        {
            continue;
        }
        if remaining_history_items == 0 || msg.content.len() > remaining_history_bytes {
            break;
        }
        remaining_history_items -= 1;
        remaining_history_bytes -= msg.content.len();
        selected[index] = true;
    }
    let compact = (outcome == "compact").then_some(crate::threads::profile::Projection {
        entries: eligible.len(),
        handoff_id: thread.clear_events.last().map(|e| e.handoff_message_id.clone()),
        summarized: summarized.is_some(),
    });
    let has_handoff = handoff_active || clear.is_some();
    if has_handoff && let Some((message, _, _)) = eligible.first_mut() {
        message.verified_handoff = true;
    }
    let injected = restore.is_some();
    if let Some(content) = restore {
        // Share the reserved history slot with an existing clear snapshot.
        if has_handoff {
            eligible[0].0.content.push('\n');
            eligible[0].0.content.push_str(&content);
        } else {
            messages.push(ChatMessage { verified_handoff: true, ..ChatMessage::assistant(content) });
        }
    }
    messages.extend(
        eligible
            .into_iter()
            .zip(selected)
            .filter_map(|((msg, _, _), keep)| keep.then_some(msg)),
    );
    messages.extend(lookup);
    let restore_receipt = restore_sha.map(|sha| (sha, window));
    if let Some((_, window)) = &restore_receipt {
        // A restore receipt is committed before dispatch. Check the complete
        // framed history here, even when clear and compaction are disabled.
        let budget = crate::handoff_budget::restore_budget(
            *window, &prompt, input.frozen_tokens * crate::handoff_budget::BYTES_PER_TOKEN, 0,
        );
        crate::web_host_routes::trim_restore_history(&mut messages, budget)
            .map_err(|code| error(413, code))?;
    }
    messages.push(ChatMessage::user(prompt));
    // Auto is an intermediate placement request. Its worker or inline
    // dispatch enforces the concrete target after selection.
    let deferred_placement = input.recorded_web && input.target == "auto";
    let generated = clear.is_some() || bookmark.first().is_some_and(|m| m.is_handoff_snapshot());
    let local_snapshot = generated && !injected && crate::auto_router::is_local_provider(&input.target);
    if !deferred_placement && (profile.bindings.ml_claude_excluded == Some(true)
        || messages.iter().any(|m| m.verified_handoff && handoff_has_ml(&m.content, local_snapshot)))
        && !crate::wake_inbox::mailbox::verified_binding(&input.target, &input.model) {
        return Err(error(409, "ml_provider_excluded"));
    }
    let projection = (restore_receipt.is_some() || compact.is_some() || (action == ContextAction::None && decision.rearm)).then(|| {
        Pending::Projection {
            id: thread.id.clone(),
            revision: profile.revision,
            global: Box::new(policy.clone()),
            tail: thread.messages.last().map(|m| m.id.clone()),
            compact,
            restore_receipt,
            rearm: decision.rearm,
            at: now,
        }
    });
    Ok(Assembly {
        projection,
        messages,
        action: outcome,
        clear,
    })
}

fn pinned(m: &crate::threads::ThreadMessage) -> bool {
    m.metadata.as_ref().is_some_and(|meta| meta["pinned"] == true || meta["protected"] == true)
}

// Only an audited automatic snapshot can omit its generated header (which
// names the local provider and says "zero-LLM"). Inspect all quoted work,
// and fail closed on unfamiliar formats, manual handoffs and new bundles.
fn handoff_has_ml(text: &str, local_snapshot: bool) -> bool {
    let payload = if local_snapshot {
        text.split_once("\n## Last assistant message (excerpt)\n")
            .map_or(text, |(_, excerpt)| excerpt)
    } else {
        text
    };
    crate::dispatch_eval::ml_isolation::marker(payload)
}

fn snapshot_covers(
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
    effective_provider: &str,
) -> Result<bool, Response> {
    let policy = store.context_policy().map_err(|_| error(500, "context_policy_unavailable"))?;
    let (profile, effective, verified) = lifecycle::load(store, thread, &policy)?;
    if profile.bindings.ml_claude_excluded == Some(true) {
        return Ok(true);
    }
    let (history, active) = thread.verified_history().map_err(|_| error(409, "invalid_handoff"))?;
    if active && history.first().is_some_and(|m| {
        let local_snapshot = m.is_handoff_snapshot() && crate::auto_router::is_local_provider(effective_provider);
        handoff_has_ml(&m.content, local_snapshot)
    }) {
        return Ok(true);
    }
    let Some(v) = verified.as_ref().filter(|_| effective.auto_restore_enabled
        && crate::threads::bookmark::bookmark_restore_state(&profile, verified.as_ref()).needs_restore)
    else {
        return Ok(false);
    };
    // A matching clear replays just the summary, without the bundle's thread key.
    Ok(if active && snapshot_covers(v, history.first()) {
        crate::dispatch_eval::ml_isolation::marker(&v.bookmark.summary)
    } else {
        crate::dispatch_eval::ml_isolation::marker(&v.prompt_context())
    })
}

/// Apply the same policy to recorded web prompts before appending the current user turn.
#[allow(clippy::too_many_arguments)]
pub(crate) fn recorded_history(
    store: &ThreadStore,
    thread: &ThreadRecord,
    request: &crate::web_host_routes::ResolvedPromptRequest,
    raw_prompt: &str,
    frozen_bytes: usize,
    generation: &mut String,
    pending: &mut Option<Pending>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Vec<ChatMessage>>, Response> {
    let policy = store
        .context_policy()
        .map_err(|_| error(500, "context_policy_unavailable"))?;
    *generation = crate::frozen_context::generation(thread);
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
        target: request.provider.clone(),
        recorded_web: true,
        frozen_tokens: (frozen_bytes as u64).div_ceil(crate::handoff_budget::BYTES_PER_TOKEN),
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
        history_budget + request.prompt.len(),
        &input,
        &policy,
        store,
        now,
    )?;
    assembly.messages.pop();
    if let Some(plan) = assembly.clear {
        *generation = plan.at.to_rfc3339();
        *pending = Some(Pending::Clear(Box::new(plan)));
    } else {
        *pending = assembly.projection;
    }
    Ok(Some(assembly.messages))
}
