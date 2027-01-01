//! Record an admitted prompt, attach frozen context and clear superseded holds.

use super::*;

fn wake_retry(thread: &ThreadRecord, raw_prompt: &str) -> Option<ThreadMessage> {
    thread.post_clear_messages().0.iter().rev()
        .find(|m| matches!(m.role.as_str(), "user" | "assistant")
            || (m.role == "system" && m.kind.as_deref() == Some("restart_continuation")))
        .filter(|m| m.role == "user" && m.content == raw_prompt
            && m.metadata.as_ref().is_some_and(|v| v["account_watch"] == true))
        .cloned()
}

/// An admitted prompt and the settings that decide what history and holds it keeps.
#[derive(Clone, Copy)]
pub(super) struct PromptRecord<'r, 'a> {
    pub(super) admission: &'r prompt_thread_admission::ThreadAdmission<'r>,
    pub(super) thread_id: Option<&'r str>,
    pub(super) raw_prompt: &'r str,
    pub(super) has_harness: bool,
    pub(super) cli_arguments: bool,
    pub(super) ml_isolation: Option<bool>,
    pub(super) config: Option<&'a WebHostConfig>,
    pub(super) now: DateTime<Utc>,
    pub(super) recovery: Option<&'r HeldPrompt>,
}

pub(super) fn record_prompt<'a>(
    record: PromptRecord<'_, 'a>,
    resolved: &mut ResolvedPromptRequest,
    mut core: crate::frozen_context::Core,
    turn: &mut PromptTurn<'a>,
    explicit: Option<&mut AutoRoutePolicy>,
    mut deferred: Option<&mut Option<(String, u64)>>,
) -> Result<Option<ThreadMessage>, Response> {
    let PromptRecord {
        admission, thread_id, raw_prompt, has_harness, cli_arguments, ml_isolation, config, now,
        recovery,
    } = record;
    let frozen_bytes = config
        .and_then(|cfg| cfg.frozen_context.as_ref())
        .map(|_| core.len());
    // An Auto primary with eligible fallback peers or a classified primary names only
    // the first attempt. Dispatch checks each candidate's window on a private copy.
    let classified = config.is_some_and(|cfg| cfg.scheduled_compute.is_some());
    let hinted = classified
        || (explicit.is_none()
            && deferred.is_some()
            && (turn.defer_cloud_window
                || is_local_provider(&resolved.provider)
                || resolved.provider == COLAB_PROVIDER));
    let single_target = explicit.is_some() && !classified
        && (!matches!(resolved.provider.as_str(), "local" | "colab")
            || resolved.model.as_deref().is_some_and(|m| !m.is_empty() && !m.eq_ignore_ascii_case("auto")));
    // Finish assembly inside the pre-write hook, before either log can persist the turn.
    let prepare = |resolved: &mut ResolvedPromptRequest,
                   generation,
                   history_window: Option<u64>,
                   window: Option<u64>| -> Result<(), Response> {
        if let Some(store) = config.and_then(|cfg|cfg.frozen_context.as_ref()) {
            super::routine::assemble(store, &mut core, resolved, raw_prompt, thread_id)?;
        }
        core.attach(resolved, thread_id, generation, has_harness);
        // Routing may add a frozen packet or image inputs after history selection.
        // Refuse before the journal or either log can consume the restore.
        let (_, history) = crate::frozen_context::split_cli(&resolved.history);
        if window.is_some() && !history.iter().any(|m| m.verified_handoff) {
            return Err(error(409, "restore_unavailable"));
        }
        let sized = history_window.filter(|_| single_target);
        turn.history_window = window.or(sized);
        let retained = sized.filter(|_| history.iter().any(|m| m.protected()));
        if let Some(limit) = window.or(retained) {
            resolved.trim_for_restore(limit).map_err(|code| error(413, code))?;
        }
        if cli_arguments {
            super::cli_command_spec::check_handoff_budget(resolved)
                .map_err(|(status, code)| error(status, code))?;
        }
        if let Some(policy) = explicit {
            prompt_dispatch::check_explicit(policy, resolved, turn.interactive_pin)?;
        }
        if let Some(journal) = config.and_then(|cfg| cfg.journal.as_ref()) {
            let generated = resolved.prompt_id.is_none().then(crate::storage::nonce).and_then(Result::ok);
            if let Some(id) = resolved.prompt_id.as_deref().or(generated.as_deref()) {
                match journal.start(id, thread_id, resolved, turn.payload_sha256.as_deref()) {
                    Ok(running) => turn.durable = Some(running),
                    // Never launch a second attempt beside a live or completed one.
                    Err(refused) if turn.asynchronous || refused.duplicate => return Err(refused.response),
                    Err(_) => eprintln!("prompt turn journal unavailable"),
                }
            }
        }
        Ok(())
    };
    // Staging strips caller-supplied saved_path values and resolves upload_id.
    // Keep request order (staged paths are grouped by cleanup ownership).
    let image_ids: Vec<String> = resolved.attachments.iter().filter_map(|attachment| {
        let path = Path::new(attachment["saved_path"].as_str()?);
        let id = path.file_name()?.to_str()?;
        let ext = path.extension()?.to_str()?;
        (id.starts_with(UPLOAD_ID_PREFIX)
            && matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp"))
            .then(|| id.to_owned())
    }).collect();
    let user_message = match admission.recording {
        Some((_, id)) => {
            let active = turn
                .active
                .as_ref()
                .expect("recording requires an active thread prompt");
            let mut restore_reservation = None;
            let (message, cleared) =
                active.record_run(turn.account_watch.is_some(), raw_prompt, &image_ids, now, &mut turn.mutated, |store| {
                    let Ok(thread) = store.get_thread(id) else {
                        return Err(error(500, "thread_read_failed"));
                    };
                    if let Some(recovery) = recovery
                        && (!recovery.matches_thread(&thread)
                            || !store.allows_limit_recovery(id, now.timestamp_millis()))
                    {
                        return Err(error(409, "recovery_superseded"));
                    }
                    let mut pending = None;
                    let history_window = match crate::harness_api::recorded_history(
                        store,
                        &thread,
                        resolved,
                        raw_prompt,
                        frozen_bytes,
                        hinted,
                        turn.interactive_pin && single_target,
                        ml_isolation,
                        &mut pending,
                        now,
                    ) {
                        Ok(Some((history, window))) => {
                            resolved.history = history;
                            Some(window)
                        }
                        Ok(None) => {
                            if frozen_bytes.is_some() {
                                apply_thread_epoch(&thread, &mut resolved.history);
                            }
                            None
                        }
                        Err(response) => return Err(response),
                    };
                    // A changed batch or restart continuation needs its own message and run ID.
                    let retry = if turn.account_watch.is_some() && !matches!(pending, Some(crate::harness_api::Pending::Clear(_))) {
                        wake_retry(&thread, raw_prompt)
                    } else {
                        None
                    };
                    if let Some(user) = &retry
                        && let Some(i) = resolved.history.iter().rposition(|m| matches!(m.role, ChatRole::User | ChatRole::Assistant))
                        && matches!(resolved.history[i].role, ChatRole::User)
                        && resolved.history[i].content == user.content
                    {
                        resolved.history.remove(i);
                    }
                    let generation = match &pending {
                        Some(crate::harness_api::Pending::Clear(plan)) => plan.at.to_rfc3339(),
                        _ => crate::frozen_context::generation(&thread),
                    };
                    let restore_window = match &pending {
                        Some(crate::harness_api::Pending::Clear(plan)) => Some(plan.window_tokens),
                        Some(crate::harness_api::Pending::Projection {
                            restore_receipt: Some((_, window)),
                            ..
                        }) => Some(*window),
                        _ => None,
                    };
                    #[cfg(test)]
                    if let Some(hook) = BEFORE_RESTORE_LOCK_HOOK.with_borrow_mut(Option::take) {
                        hook();
                    }
                    if pending
                        .as_ref()
                        .is_some_and(crate::harness_api::Pending::needs_restore_reservation)
                    {
                        match store.try_lock_thread_restore(id) {
                            Ok(Some(lock)) => restore_reservation = Some(lock),
                            Ok(None) => return Err(error(409, "restore_already_in_flight")),
                            Err(_) => return Err(error(500, "threads_unavailable")),
                        }
                    }
                    let mut deferred_receipt = None;
                    if deferred.is_some()
                        && matches!(
                            pending,
                            Some(crate::harness_api::Pending::Projection {
                                compact: None,
                                rearm: false,
                                ..
                            })
                        )
                    {
                        let mut plan = pending.take().expect("matched restore-only projection");
                        deferred_receipt = plan.defer_receipt();
                        // Revalidate snapshot and pending bookmark under threads.lock now that
                        // `.restore.lock` is held, before prepare/journal/log side effects.
                        plan.commit_with_user(store, None)?;
                    }
                    turn.recorded_window = Some(loopback_text::RecordedWindow::new(&thread.id, &generation));
                    prepare(resolved, generation, history_window, restore_window)?;
                    // Placement may send only the raw task, or late model validation may fail.
                    // Keep compaction and the user write atomic while deferring the
                    // restore receipt until admission with the protected history.
                    if let Some(slot) = deferred.as_deref_mut() {
                        if let Some(plan) = &mut pending {
                            *slot = plan.defer_receipt();
                        } else if deferred_receipt.is_some() {
                            *slot = deferred_receipt;
                        }
                    }
                    Ok((pending, retry))
                })?;
            // A clear creates a new digest inside the audited write.
            if let Some(slot) = deferred {
                if cleared.is_some() {
                    *slot = cleared;
                }
                turn.restore_reservation = restore_reservation;
            }
            Some(message)
        }
        None => {
            // Only a request that passed validation and owns the thread's
            // prompt slot reaches here, so rejected sends never touch the thread.
            prepare(resolved, String::new(), None, None)?;
            if admission.log_in_thread {
                // Passive logs still use their existing Markdown display format.
                let mut display = raw_prompt.to_owned();
                for id in image_ids {
                    display.push_str(&format!("\n\n![Attached image](/v1/uploads/{id})"));
                }
                turn.log =
                    passive_thread_log::PassiveThreadLog::begin(thread_id, &display, config, now);
                turn.mutated = turn.log.is_some();
            }
            None
        }
    };
    if recovery.is_none() && !config.is_some_and(|cfg| cfg.scheduled_turn)
        && user_message.is_some()
        && let Some((id, cfg)) = thread_id.zip(config)
    {
        cfg.drop_held_prompt(id);
    }
    Ok(user_message)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    static BEFORE_RESTORE_LOCK_HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}
