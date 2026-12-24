//! Honest delivery of a message to a thread that may already be running a turn.
//! `delivered_mode` reports what happened: `steered` only after the running agent
//! acknowledged the text, `queued` while it waits, `started` for a normal turn.

use super::*;
use std::ops::ControlFlow::{self, Break, Continue};

/// A live runner reserves a steer within one 40 ms poll. An item still waiting after
/// this has no live reader, so the caller should not be kept.
const PICKUP_WAIT: Duration = Duration::from_millis(150);
/// Longest wait for a reserved steer to be acknowledged. Later receipts reach the trace.
const ACK_WAIT: Duration = Duration::from_millis(750);
#[cfg(not(test))]
const INTERRUPT_WAIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const INTERRUPT_WAIT: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_millis(20);

pub(super) const STARTED: &str = "started";
pub(super) const ACCEPTED_EVENT: &str = "Steer accepted";

impl WebHostConfig {
    /// The running prompt that could read a steer sent to `target` (a thread or prompt ID).
    fn running_prompt(&self, target: &str) -> Option<String> {
        let active = self
            .active_thread_prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match active.get(target) {
            Some(state) => state.prompt_id.clone(),
            None => {
                drop(active);
                let trace = self.prompt_trace_store.snapshot(target, Some(usize::MAX));
                (trace.found && !trace.done).then(|| target.to_owned())
            }
        }
    }

    fn steer_acknowledged(&self, prompt: &str, steer: &str) -> bool {
        self.prompt_trace_store
            .snapshot(prompt, None)
            .events
            .iter()
            .any(|event| event.title == ACCEPTED_EVENT && event.detail == steer)
    }

    /// Wait briefly for the runner's own acknowledgement. Anything else is `queued`.
    fn steer_outcome(&self, target: &str, prompt: Option<&str>, steer: &str) -> &'static str {
        let Some(prompt) = prompt else { return "queued" };
        let started = Instant::now();
        loop {
            if self.steer_acknowledged(prompt, steer) {
                return "steered";
            }
            let waited = started.elapsed();
            let unread = waited >= PICKUP_WAIT
                && self
                    .prompt_steer_queue
                    .try_list(target)
                    .map_or(true, |items| items.iter().any(|item| item.id == steer));
            if unread || waited >= ACK_WAIT {
                return "queued";
            }
            std::thread::sleep(POLL);
        }
    }
}

pub(super) fn steer_receipt(
    cfg: &WebHostConfig,
    target: &str,
    item: &PromptSteerItem,
    queued_count: usize,
    target_active: bool,
) -> Response {
    let prompt = target_active.then(|| cfg.running_prompt(target)).flatten();
    let delivered = cfg.steer_outcome(target, prompt.as_deref(), &item.id);
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "steer": item,
            "queued_count": queued_count,
            "target_active": target_active,
            "delivery": if target_active { STEER_DELIVERY_ACTIVE_TURN } else { STEER_DELIVERY_NEXT_TURN },
            "delivered_mode": delivered,
            "steer_id": item.id,
            "prompt_id": prompt,
        }),
    )
}

/// Apply `delivery_mode` before the thread's prompt slot is taken. `Break` is the final
/// answer. `Continue` starts a normal turn, with the thread lock when an interrupt won it.
pub(super) fn deliver(
    mode: PromptDeliveryMode,
    req: &PromptRequest,
    options: &PromptOptions,
    config: Option<&WebHostConfig>,
    now: DateTime<Utc>,
) -> ControlFlow<Response, Option<crate::storage::FileLock>> {
    let Some((cfg, thread)) = config.zip(options.thread_id.as_deref()) else {
        return Continue(None);
    };
    let prompt_id = options.prompt_id.as_deref();
    let running = {
        let active = cfg
            .active_thread_prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match active.get(thread) {
            Some(state) => state.prompt_id.clone(),
            None => return Continue(None),
        }
    };
    // A repeated request must never steer or interrupt the turn it started.
    if prompt_id.is_some_and(|id| {
        running.as_deref() == Some(id)
            || cfg.journal.as_ref().is_some_and(|journal| journal.lookup(id).is_some())
    }) {
        return Continue(None);
    }
    match mode {
        PromptDeliveryMode::Steer => {
            // A steer is text inside a turn whose files and permissions are already fixed.
            // Refuse limits it cannot apply instead of dropping them.
            if !req.attachments.is_empty()
                || req.permission_mode.is_some()
                || req.read_only == Some(true)
                || req.task_packet.is_some()
            {
                return Break(error(409, "steer_options_unsupported"));
            }
            let key = [req.client_request_id.as_deref(), prompt_id]
                .into_iter()
                .flatten()
                .find(|id| validate_id(id).is_ok());
            let body = json!({
                "thread_id": thread, "message": req.prompt, "requestId": key, "whenIdle": "reject",
            });
            let response =
                respond_prompt_steer("POST", None, body.to_string().as_bytes(), Some(cfg), now);
            // The turn ended first, so nothing was queued. Send this as a normal turn.
            if response.status == 409 && error_code(&response).as_deref() == Some("thread_idle") {
                return Continue(None);
            }
            Break(response)
        }
        PromptDeliveryMode::Interrupt => {
            let stopped = cfg.interrupt_thread_prompt(thread, running.as_deref());
            // A turn that is already finishing needs no signal, only the wait below.
            if stopped.status != 202
                && error_code(&stopped).as_deref() != Some("no_active_thread_prompt")
            {
                return Break(stopped);
            }
            let started = Instant::now();
            while started.elapsed() < INTERRUPT_WAIT {
                if !cfg.is_thread_prompt_active(thread) {
                    let lock = cfg
                        .prompt_threads
                        .as_ref()
                        .map(|store| store.lock().map(|store| store.try_lock_thread_prompt(thread)));
                    let lock = match lock {
                        None => None,
                        Some(Ok(Ok(Some(lock)))) => Some(lock),
                        Some(_) => {
                            std::thread::sleep(POLL);
                            continue;
                        }
                    };
                    // The stop may have been pressed while the old turn was ending.
                    if cfg.core_dir.as_deref().is_some_and(crate::estop::active) {
                        return Break(error(503, crate::estop::BLOCKED));
                    }
                    return Continue(lock);
                }
                std::thread::sleep(POLL);
            }
            // The old turn is still stopping. Keep the message for the thread's next turn.
            if !req.attachments.is_empty() {
                return Break(error(409, "thread_prompt_already_running"));
            }
            match cfg.prompt_steer_queue.enqueue(thread, &req.prompt, now) {
                Ok((item, count)) => Break(steer_receipt(cfg, thread, &item, count, false)),
                Err((status, code)) => Break(error(status, code)),
            }
        }
    }
}

fn error_code(response: &Response) -> Option<String> {
    serde_json::from_slice::<Value>(&response.body).ok()?["error"]["code"]
        .as_str()
        .map(str::to_owned)
}

#[cfg(test)]
#[path = "prompt_delivery_tests.rs"]
mod prompt_delivery_tests;
