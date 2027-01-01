use super::*;
mod lifecycle;
mod recorded;
pub(crate) use recorded::{recorded_history, recorded_ml_context};
use recorded::snapshot_covers;
mod receipts;
#[cfg(test)]
mod restore_tests;
mod tool_history;
use crate::context_policy::*;
use crate::threads::{PendingClear, ThreadStore};
pub(crate) use lifecycle::{NativePlan, Pending};

pub(super) struct Assembly {
    pub messages: Vec<ChatMessage>,
    pub window_tokens: u64,
    pub action: &'static str,
    pub clear: Option<PendingClear>,
    pub projection: Option<Pending>,
}

mod policy;
pub(crate) use policy::resolve_model_policy;
pub(super) use policy::resolve_policy;

pub(super) struct ThreadSystemContext {
    pub system: Option<String>,
    pub volatile_tail: String,
}

/// Reserve the immutable system prefix (Bands 0–1) and collect turn-volatile context
/// (`git HEAD`/`branch`, `routine` prefs, `observation_digest`) for the final user turn.
pub(super) fn thread_system(
    service: &HarnessService,
    thread: &ThreadRecord,
    input: &PromptBody,
    budget: usize,
) -> Result<ThreadSystemContext, Response> {
    // Match the report's daemon-only budget. The caller still counts toward
    // the complete transport window, including its separator before grounding.
    let caller = input.system.as_deref().unwrap_or_default();
    let mut system = String::new();
    crate::prompt_budget_report::ground(&mut system, &thread.id, thread.project_id.as_deref());
    let grounding_bytes = system.len();
    let separator = if !caller.is_empty() && !system.is_empty() { "\n\n" } else { "" };
    let mut core = crate::frozen_context::Core::load(
        service.frozen_context.as_ref(),
        thread.project_id.as_deref(),
    )
    .map_err(|code| error(413, code))?;
    let obs_tail = core.take_observation_tail().unwrap_or_default();
    let frozen_bytes = core.len();
    if let Some(prefix) = core.freeze(
        Some(&thread.id),
        crate::frozen_context::generation(thread),
        &input.target,
        Some(&input.model),
    ) {
        system.insert_str(0, &prefix);
    }
    let mut volatile_tail = String::new();
    if let Some(store) = service.frozen_context.as_ref() {
        let project = thread.project_id.as_deref();
        let prefs = crate::project_memory::Store::new(&store.source.0)
            .preferences(project, Some(&thread.id));
        let split = crate::prompt_budget_report::packet_split(
            store, project, &system, &prefs, &obs_tail,
        )
        .map_err(|code| error(413, code))?;
        split.insert_after_frozen(&mut system, frozen_bytes);
        volatile_tail = split.volatile_tail;
    } else if !obs_tail.is_empty() {
        volatile_tail = obs_tail;
    }
    if system.len() + caller.len() + separator.len() + volatile_tail.len() + input.prompt.len() > budget {
        return Err(error(400, "protected_context_too_large"));
    }
    let at = system.len() - grounding_bytes;
    system.insert_str(at, separator);
    system.insert_str(at, caller);
    Ok(ThreadSystemContext {
        system: (!system.is_empty()).then_some(system),
        volatile_tail,
    })
}

/// Assemble bounded chronological `user`/`assistant` context from one persisted thread.
/// Honors the thread's clear boundary (including its sanitized handoff if it fits),
/// deduplicates the current user message if already appended, and never exceeds `budget_bytes`
/// for assembled history (nor total messages when `system` + `prompt` fit within `budget_bytes`).
#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "test wrapper that forwards the separate assembly inputs"
)]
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
    assemble_for_provider_with_tail(
        thread,
        system,
        prompt,
        AssemblyContext { volatile_tail: "", budget_bytes, input, policy, store, now, authorized_provider: &input.target },
    )
}

/// Variant of [`assemble_thread_messages`] that inserts turn-volatile context (`git`, `routine`,
/// `observation_digest`) into the final user turn before `RAG_TAIL_MARKER_BEGIN` PRIOR to
/// token budgeting, `restore_budget`/`trim_restore_history`, and `ml_isolation_enabled` scanning.
#[allow(
    clippy::too_many_arguments,
    reason = "integration tests call this stable shape with separate inputs"
)]
pub(super) fn assemble_thread_messages_with_tail(
    thread: &ThreadRecord,
    system: Option<String>,
    prompt: String,
    volatile_tail: &str,
    budget_bytes: usize,
    input: &PromptBody,
    policy: &ContextPolicy,
    store: &ThreadStore,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Assembly, Response> {
    assemble_for_provider_with_tail(
        thread,
        system,
        prompt,
        AssemblyContext { volatile_tail, budget_bytes, input, policy, store, now, authorized_provider: &input.target },
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "forwards the separate assembly inputs of its callers unchanged"
)]
fn assemble_for_provider(
    thread: &ThreadRecord,
    system: Option<String>,
    prompt: String,
    budget_bytes: usize,
    input: &PromptBody,
    policy: &ContextPolicy,
    store: &ThreadStore,
    now: chrono::DateTime<chrono::Utc>,
    authorized_provider: &str,
) -> Result<Assembly, Response> {
    assemble_for_provider_with_tail(
        thread,
        system,
        prompt,
        AssemblyContext { volatile_tail: "", budget_bytes, input, policy, store, now, authorized_provider },
    )
}

/// The limits, policy and provider that bound one assembled prompt.
struct AssemblyContext<'a> {
    volatile_tail: &'a str,
    budget_bytes: usize,
    input: &'a PromptBody,
    policy: &'a ContextPolicy,
    store: &'a ThreadStore,
    now: chrono::DateTime<chrono::Utc>,
    /// Only this provider may receive stored tool output.
    authorized_provider: &'a str,
}

fn assemble_for_provider_with_tail(
    thread: &ThreadRecord,
    system: Option<String>,
    prompt: String,
    context: AssemblyContext<'_>,
) -> Result<Assembly, Response> {
    let AssemblyContext { volatile_tail, budget_bytes, input, policy, store, now, authorized_provider } = context;
    let (post_clear, handoff_active) = thread
        .verified_history()
        .map_err(|_| error(409, "invalid_handoff"))?;

    // Replay the verified bookmark first, followed by retained pins and newer turns.
    // Never use a pre-clear assistant message as the source for another snapshot.
    let (bookmark, newer) = post_clear.split_at(usize::from(handoff_active));
    let earlier = retained_before_clear(thread, post_clear.len(), input.recorded_web);
    let leading: Vec<_> = bookmark.iter().chain(earlier).collect();
    let count = leading.len();
    let (history, repair) = tool_history::repaired(leading.into_iter().chain(newer), count);
    if !repair.is_clean() {
        eprintln!(
            "tool history repaired: orphans_removed={} dangling_stubbed={} reordered={}",
            repair.orphans_removed, repair.dangling_stubbed, repair.reordered
        );
    }
    let mut authorized = false;
    let mut eligible: Vec<_> = history
        .into_iter()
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
                    receipts::authorize(store, thread, authorized_provider)?;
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

    // Count the current prompt once (matching raw stored prompt before tail insertion),
    // then insert volatile_tail BEFORE budgeting, trim_restore_history, and ML isolation scan.
    let duplicate = eligible
        .last()
        .is_some_and(|(m, _, _)| m.role == ChatRole::User && m.content == prompt);
    let history_len = eligible.len() - usize::from(duplicate);
    let mut prompt = prompt;
    crate::web_host_routes::routine::insert_before_rag_tail(&mut prompt, volatile_tail);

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
    let protected = eligible[..history_len].iter().any(|(_, protected, _)| *protected);
    let (effective, capacity) = resolve_policy(&inherited, input, &store.registry)?;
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
    let decision = lifecycle::decide(lifecycle::DecisionContext {
        input,
        policy: &effective,
        profile: &profile,
        used,
        capacity,
        idle,
        prefix_tokens,
        mid_tool_chain,
        store,
        thread,
        has_reply: latest.is_some(),
        bookmark_available: latest.is_some_and(|m| !m.partial && !m.content.trim().is_empty()),
        compact_enabled: inherited.auto_compact_enabled,
        handoff_tokens: &|| {
            let last = latest.filter(|m| !m.partial && !m.content.trim().is_empty())?;
            let plan = thread.plan_clear(&last.content, now).ok()?;
            Some(estimate_text_tokens(&plan.summary))
        },
    })?;
    // Do not overwrite an unconsumed bookmark with a second clear.
    let action = if restore_sha.is_some() && decision.action == ContextAction::ClearWithHandoff {
        ContextAction::None
    } else { decision.action };
    let lookup = receipts::lookup(
        thread,
        &input.prompt,
        authorized && inherited.auto_compact_enabled && action != ContextAction::ClearWithHandoff,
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
            && inherited.auto_compact_enabled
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
                if decision.clear_limit > 0
                    && prefix_tokens + estimate_text_tokens(&plan.summary) >= decision.clear_limit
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
                None => compact_deterministically(&turns, used, decision.compact_trigger),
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
    let candidates = eligible.iter().enumerate().filter(|(index, (_, protected, _))| {
        !*protected && !summarized.as_ref()
            .is_some_and(|turns| turns.get(*index).is_some_and(Vec::is_empty))
    });
    if input.history_epochs {
        remaining_history_items = crate::web_host_routes::routine::epoch_len(
            candidates.clone().map(|(_, (msg, _, _))| msg.content.len()),
            remaining_history_bytes, remaining_history_items,
        );
    }
    for (index, (msg, _, _)) in candidates.rev() {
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
    // Native calls have no later placement step. Web fallback still needs the
    // untrimmed suffix to decide whether to substitute the verified bookmark.
    let has_handoff = handoff_active || clear.is_some();
    if has_handoff && let Some((message, _, _)) = eligible.first_mut() {
        message.verified_handoff = true;
        message.generated_snapshot = clear.is_some() || bookmark.first().is_some_and(|m| m.is_handoff_snapshot());
    }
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
    let native_protected = !input.recorded_web && (protected || lookup.is_some());
    messages.extend(lookup);
    let restore_receipt = restore_sha.map(|sha| (sha, window));
    if native_protected || clear.is_some() || restore_receipt.is_some() {
        let limit = clear.as_ref().map_or(window, |plan| plan.window_tokens);
        let (prefix, _) = crate::frozen_context::split_cli(&messages);
        let frozen = (prefix.len() as u64).max(input.frozen_tokens * crate::handoff_budget::BYTES_PER_TOKEN);
        let budget = crate::handoff_budget::restore_budget(limit, &prompt, frozen, 0);
        crate::web_host_routes::trim_restore_history(&mut messages, budget)
            .map_err(|code| error(413, code))?;
    }
    messages.push(ChatMessage::user(prompt));
    let ml_isolation_enabled = input
        .ml_isolation_override
        .unwrap_or_else(|| crate::toggles::ml_isolation_enabled(store.state_dir()));
    // Auto is an intermediate placement request. Its worker or inline
    // dispatch enforces the concrete target after selection.
    let deferred_placement = input.recorded_web && (input.target == "auto"
        // An explicit chat pin is rechecked after attaching the frozen context.
        || (input.interactive_pin
            && crate::runner::targets::ml_model(&input.target).is_some()
            && !crate::dispatch_eval::ml_isolation::is_claude_identifier(&input.model)));
    if ml_isolation_enabled && !deferred_placement && (profile.bindings.ml_claude_excluded == Some(true)
        // Recorded web prompts inspect the full packet again after late Auto
        // promotion. Native prompts have no later admission step.
        || messages.iter().any(|m| (!input.recorded_web || m.verified_handoff) && m.has_ml_context()))
        && !crate::wake_inbox::mailbox::verified_binding(&input.target, &input.model) {
        return Err(error(409, "ml_provider_excluded"));
    }
    let compact_snapshot = (compact.is_some() && decision.require_bookmark_verified).then(|| {
        let input = latest
            .filter(|m| !m.partial && !m.content.trim().is_empty())
            .map(|m| {
                crate::threads::bookmark::BookmarkInput {
                    source: crate::threads::bookmark::BookmarkSource::AutoCompact,
                    // Staging escapes, redacts and bounds the text. Cutting it here first could
                    // split a secret so that redaction no longer recognizes it.
                    summary: m.content.clone(),
                    message_id: Some(m.id.clone()),
                    active_goals: Vec::new(),
                    pending_tasks: Vec::new(),
                    open_files: Vec::new(),
                    key_decisions: Vec::new(),
                    next_step: None,
                    generation: None,
                }
            });
        Box::new(crate::threads::profile::CompactSnapshotRequest {
            require_verified: true,
            input,
        })
    });
    // Only a compaction that dropped history can have lost an unsaved snapshot.
    let snapshot_alert = (compact.is_some() && decision.backstop_snapshot_alert).then(|| {
        eprintln!(
            "warning: compacting thread {} at backstop without verified snapshot (snapshot_failed_backstop_alert)",
            thread.id
        );
        "snapshot_failed_backstop_alert".to_owned()
    });
    let projection = (restore_receipt.is_some()
        || compact.is_some()
        || (action == ContextAction::None && decision.rearm))
        .then(|| Pending::Projection {
            id: thread.id.clone(),
            revision: profile.revision,
            global: Box::new(policy.clone()),
            tail: thread.messages.last().map(|m| m.id.clone()),
            compact,
            restore_receipt,
            defer_restore: false,
            rearm: decision.rearm,
            snapshot_alert,
            compact_snapshot,
            at: now,
        });
    Ok(Assembly {
        projection,
        window_tokens: window,
        messages,
        action: outcome,
        clear,
    })
}

fn retained_before_clear(
    thread: &ThreadRecord, post_clear_len: usize, recorded_web: bool,
) -> impl Iterator<Item = &crate::threads::ThreadMessage> {
    let earlier = &thread.messages[..thread.messages.len() - post_clear_len];
    let start = earlier.iter().rposition(|m| m.is_context_reset()).map_or(0, |i| i + 1);
    earlier[start..].iter().filter(move |m| {
        (pinned(m) || (recorded_web && m.role == "system")) && !m.is_handoff_snapshot()
    })
}

fn pinned(m: &crate::threads::ThreadMessage) -> bool {
    m.metadata.as_ref().is_some_and(|meta| meta["pinned"] == true || meta["protected"] == true)
}

#[cfg(test)]
mod volatile_tail_tests {
    use super::*;
    use crate::memory_files::{MemoryFileStore, MemorySlot};
    use crate::native_harness::{
        ChatTransport, ChatTransportRequest, ChatTransportResponse, MapSecretProvider,
        NativeHarnessError, NativeHarnessRunner,
    };
    use crate::project_memory::routine::Capture;
    use crate::runner::{SessionService, StubAgentRunner};
    use crate::threads::NewThread;
    use crate::workspace_routes::WorkspaceRoots;
    use std::process::Command;

    struct DummyTransport;
    impl ChatTransport for DummyTransport {
        fn post_chat_completions(
            &self,
            _: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            Err(NativeHarnessError::InvalidConfig("unused".into()))
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git").current_dir(dir).args(args).output().expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    struct CleanupDir(std::path::PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn setup(
        dir: &std::path::Path,
        reg: WorkspaceRoots,
        workspace: Option<&str>,
        provider: &str,
        target: &str,
        model: &str,
    ) -> (Arc<crate::frozen_context::Store>, ThreadRecord, SessionService, HarnessService) {
        let mut proj = serde_json::json!({
            "id": "demo", "name": "Demo",
            "rules": [{"enabled": true, "text": "Keep Bands 0-1 frozen"}]
        });
        if let Some(ws) = workspace {
            proj["workspace"] = serde_json::json!(ws);
        }
        std::fs::write(dir.join("projects.json"), serde_json::json!([proj]).to_string()).unwrap();
        let frozen = crate::frozen_context::Store::new(crate::project_rules::Source(dir.to_path_buf(), reg));
        let threads = ThreadStore::open(dir).unwrap();
        let thread = threads.create_thread(NewThread {
            id: Some(format!("thr-{target}")), title: "KV".into(),
            provider: provider.into(), model: model.into(), project_id: Some("demo".into()),
        }, chrono::Utc::now()).unwrap();
        let sessions = SessionService::new(threads, Arc::new(StubAgentRunner::new()));
        let cfg = HarnessConfig::from_config(&serde_json::json!({
            "native_harness": {
                "enabled": true,
                "targets": {target: {"kind": "ollama_local", "base_url": "http://127.0.0.1:11434", "model": model}}
            }
        })).unwrap();
        let service = HarnessService::new(
            cfg,
            NativeHarnessRunner::new(Arc::new(DummyTransport), Arc::new(MapSecretProvider::new())),
        ).with_frozen_context(frozen.clone());
        (frozen, thread, sessions, service)
    }

    fn save_obs(mem_files: &MemoryFileStore, slot: &MemorySlot, obs: &str) {
        let prev = mem_files.get(slot).unwrap();
        let doc = format!(
            "<!-- orbis:frozen-context:v1 -->\n{}\n<!-- /orbis:frozen-context -->",
            serde_json::json!({"project_id":"demo","architecture_summary":"Arch v1","observation_digest":obs})
        );
        mem_files.save(slot, &doc, prev.sha256.as_deref(), !prev.exists, 1).unwrap();
    }

    #[test]
    fn harness_thread_delivers_routine_git_and_observation_in_volatile_tail_with_frozen_bands_0_1() {
        let dir = crate::storage::tests::temp_root("harness-volatile-tail");
        // Windows temp dir lives under AppData, which personal_rag intentionally excludes.
        let repo_guard = CleanupDir(std::env::current_dir().unwrap().join(format!(
            ".harness-volatile-tail-{}",
            crate::storage::nonce().unwrap()
        )));
        std::fs::create_dir_all(&repo_guard.0).unwrap();
        let repo = repo_guard.0.clone();
        git(&repo, &["init", "-b", "branch-alpha"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("a.txt"), "v1\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-m", "init"]);

        let mut reg = WorkspaceRoots::new();
        reg.insert("demo-ws", repo.clone());
        let (frozen, thread, sessions, service) = setup(&dir, reg, Some("demo-ws"), "bonsai", "local", "m");
        let mem_files = MemoryFileStore::new(&dir);
        let slot = MemorySlot::ProjectShared { project_id: "demo".into() };

        let run_turn = |pref_cmd: &str, obs_text: &str| {
            Capture::parse(Some(&dir), pref_cmd, Some("demo"), Some(&thread.id)).unwrap().save(1_000, None).unwrap();
            save_obs(&mem_files, &slot, obs_text);
            let body = serde_json::json!({
                "target": "local", "model": "m", "thread_id": thread.id, "system": "Caller text",
                "prompt": format!("User turn{}\nretrieved excerpt", crate::dynamic_rag::RAG_TAIL_MARKER_BEGIN)
            });
            let prepared = service.prepare_with_sessions(&serde_json::to_vec(&body).unwrap(), Some(&sessions)).unwrap();
            (prepared.request.messages, crate::prompt_budget_report::budget(Some(&frozen), Some(&thread)))
        };

        let (msgs1, budget1) = run_turn("For this project, I prefer concise answers.", "obs digest 1");
        git(&repo, &["checkout", "-b", "branch-beta"]);
        std::fs::write(repo.join("a.txt"), "v2\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-m", "second"]);
        let (msgs2, budget2) = run_turn("For this project, I prefer bullet points.", "obs digest 2");

        assert_eq!(msgs1[0].role, ChatRole::System);
        let system = &msgs1[0].content;
        let revision = system.find("Orbis context revision").unwrap();
        assert!(system.find("Keep Bands 0-1 frozen").unwrap() < revision);
        assert!(revision < system.find("Caller text").unwrap());
        assert_eq!(msgs1[0].content.as_bytes(), msgs2[0].content.as_bytes());
        assert!(!msgs1[0].content.contains("branch-alpha") && !msgs1[0].content.contains("obs digest 1"));

        for (user, branch, pref, obs) in [
            (&msgs1.last().unwrap().content, "branch-alpha", "concise answers", "obs digest 1"),
            (&msgs2.last().unwrap().content, "branch-beta", "bullet points", "obs digest 2"),
        ] {
            let rag_at = user.find(crate::dynamic_rag::RAG_TAIL_MARKER_BEGIN).unwrap();
            assert!(user.find(branch).unwrap() < rag_at, "{user}");
            assert!(user.find(pref).unwrap() < rag_at, "{user}");
            assert!(user.find(obs).unwrap() < rag_at, "{user}");
        }
        assert!(budget1["sections"]["volatile"]["bytes"].as_u64().unwrap() > 0);
        assert!(budget2["sections"]["volatile"]["bytes"].as_u64().unwrap() > 0);
        assert_eq!(budget1["sections"]["stable"]["bytes"], budget2["sections"]["stable"]["bytes"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ml_marker_in_volatile_tail_still_triggers_409_ml_provider_excluded() {
        let dir = crate::storage::tests::temp_root("harness-volatile-ml-guard");
        let (_frozen, thread, sessions, service) = setup(&dir, WorkspaceRoots::new(), None, "claude", "claude", "claude-opus-5-5");
        let mem_files = MemoryFileStore::new(&dir);
        let slot = MemorySlot::ProjectShared { project_id: "demo".into() };
        save_obs(&mem_files, &slot, "Run qwen fine-tuning training loop with colab gpu weights");
        let body = serde_json::json!({"target": "claude", "model": "claude-opus-5-5", "thread_id": thread.id, "prompt": "Summarize today's notes."});
        let resp = service.prepare_with_sessions(&serde_json::to_vec(&body).unwrap(), Some(&sessions))
            .expect_err("ML markers in volatile_tail must not bypass 409 ml_provider_excluded");
        assert_eq!(resp.status, 409);
        assert!(String::from_utf8_lossy(&resp.body).contains("ml_provider_excluded"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
