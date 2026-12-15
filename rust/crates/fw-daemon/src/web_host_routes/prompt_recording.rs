//! Record an admitted prompt, attach frozen context and clear superseded holds.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn record_prompt<'a>(
    admission: &prompt_thread_admission::ThreadAdmission<'_>,
    thread_id: Option<&str>,
    raw_prompt: &str,
    resolved: &mut ResolvedPromptRequest,
    core: crate::frozen_context::Core,
    has_harness: bool,
    config: Option<&'a WebHostConfig>,
    now: DateTime<Utc>,
    recovery: Option<&HeldPrompt>,
    turn: &mut PromptTurn<'a>,
) -> Result<Option<ThreadMessage>, Response> {
    let mut generation = String::new();
    let user_message = match admission.recording {
        Some((store, id)) => {
            let Ok(store) = store.lock() else {
                return Err(error(503, "threads_unavailable"));
            };
            let Ok(thread) = store.get_thread(id) else {
                return Err(error(500, "thread_read_failed"));
            };
            if let Some(recovery) = recovery
                && (!recovery.matches_thread(&thread)
                    || !store.allows_limit_recovery(id, now.timestamp_millis()))
            {
                return Err(error(409, "recovery_superseded"));
            }
            match crate::harness_api::recorded_history(
                &store,
                &thread,
                resolved,
                core.len(),
                &mut generation,
            ) {
                Ok(Some(history)) => resolved.history = history,
                Ok(None) => {}
                Err(response) => return Err(response),
            }
            let Ok(message) = append_thread_prompt_message(&store, id, "user", raw_prompt, now)
            else {
                return Err(error(500, "thread_user_message_save_failed"));
            };
            drop(store);
            let active = turn
                .active
                .as_ref()
                .expect("recording requires an active thread prompt");
            match active.record_run(message.id.clone(), now) {
                Ok(true) => Some(message),
                Ok(false) => return Err(error(409, "prompt_interrupted")),
                Err(_) => return Err(error(500, "thread_run_save_failed")),
            }
        }
        None => {
            // Only a request that passed validation and owns the thread's
            // prompt slot reaches here, so rejected sends never touch the thread.
            if admission.log_in_thread {
                turn.log =
                    passive_thread_log::PassiveThreadLog::begin(thread_id, raw_prompt, config, now);
            }
            None
        }
    };
    core.attach(resolved, thread_id, generation, has_harness);
    if recovery.is_none()
        && user_message.is_some()
        && let Some((id, held)) = thread_id.zip(config.and_then(|cfg| cfg.held_prompts.as_ref()))
        && let Ok(mut held) = held.lock()
    {
        held.remove(id);
    }
    Ok(user_message)
}
