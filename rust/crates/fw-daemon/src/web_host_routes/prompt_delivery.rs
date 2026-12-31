//! Honest delivery of a message to a thread that may already be running a turn.
//! `delivered_mode` reports what happened: `steered` only after the running agent
//! acknowledged the text, `queued` while it waits, `started` for a normal turn.

use super::*;
use crate::runner::AgyMode;
use std::borrow::Cow;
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

/// Admission checked ESTOP before the wait, so check again. As at admission, a state
/// directory that cannot be found or read refuses the message.
fn estop_refusal(cfg: &WebHostConfig) -> Option<Response> {
    match prompt_dispatch::estop_dir(cfg).ok().flatten() {
        None => Some(error(503, "estop_unavailable")),
        Some(dir) => crate::estop::active(&dir).then(|| error(503, crate::estop::BLOCKED)),
    }
}

/// A queued message is text inside a turn whose files and permissions are already fixed.
/// Refuse limits it cannot apply instead of dropping them.
fn has_unsupported_steer_options(req: &PromptRequest) -> bool {
    !req.attachments.is_empty()
        || req.permission_mode.is_some()
        || AgyMode::resolve(req.mode.as_deref(), req.read_only == Some(true), None) == AgyMode::Plan
        || req.task_packet.is_some()
}

/// The queue's name for a request ID. Prompt IDs may hold characters or lengths the
/// queue refuses, so those are hashed instead of losing their duplicate check.
fn steer_key(id: &str) -> Cow<'_, str> {
    use sha2::{Digest, Sha256};
    if validate_id(id).is_ok() {
        Cow::Borrowed(id)
    } else {
        Cow::Owned(hex::encode(Sha256::digest(id.as_bytes())))
    }
}

pub(super) fn traced_without_journal(cfg: &WebHostConfig, id: Option<&str>) -> bool {
    cfg.journal.is_none()
        && id.is_some_and(|id| cfg.prompt_trace_store.snapshot(id, Some(usize::MAX)).found)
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
    // Outer `None` when the thread is idle. A running turn may have no prompt ID.
    let running = cfg
        .active_thread_prompts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(thread)
        .map(|state| state.prompt_id.clone());
    // A repeated request must never steer or interrupt the turn it started.
    let started_turn = |running: Option<&str>| {
        prompt_id.is_some_and(|id| {
            running == Some(id)
                || cfg.journal.as_ref().is_some_and(|journal| journal.lookup(id).is_some())
        })
    };
    if running.as_ref().is_some_and(|running| started_turn(running.as_deref())) {
        return Continue(None);
    }
    // A message already accepted as a steer must not run again as its own turn. Look
    // after reading `running`, so a turn that ends meanwhile cannot hide the steer.
    let keys: Vec<_> = [req.client_request_id.as_deref(), prompt_id]
        .into_iter()
        .flatten()
        .map(steer_key)
        .collect();
    let accepted_steer = || {
        keys.iter().find_map(|key| match cfg.prompt_steer_queue.was_accepted(thread, key) {
            Ok(false) => None,
            Ok(true) => Some(error(409, "duplicate_request_id")),
            Err((status, code)) => Some(error(status, code)),
        })
    };
    if let Some(refused) = accepted_steer() {
        return Break(refused);
    }
    let Some(running) = running else { return Continue(None) };
    // A late retry must not steer or interrupt a different turn.
    if traced_without_journal(cfg, prompt_id) {
        return Break(error(409, "duplicate_request_id"));
    }
    match mode {
        PromptDeliveryMode::Steer => {
            if has_unsupported_steer_options(req) {
                return Break(error(409, "steer_options_unsupported"));
            }
            let body = json!({
                "thread_id": thread, "message": req.prompt, "requestId": keys.first(), "whenIdle": "reject",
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
            // Do not stop a turn for a message that cannot be sent.
            if let Some(refused) = estop_refusal(cfg) {
                return Break(refused);
            }
            let stopped = cfg.interrupt_thread_prompt(thread, running.as_deref());
            // A turn that is already finishing needs no signal, only the wait below.
            if stopped.status != 202
                && error_code(&stopped).as_deref() != Some("no_active_thread_prompt")
            {
                return Break(stopped);
            }
            let started = Instant::now();
            while started.elapsed() < INTERRUPT_WAIT {
                // `Some` once the thread is free, with its lock when it has a store.
                let free = if cfg.is_thread_prompt_active(thread) {
                    None
                } else {
                    match &cfg.prompt_threads {
                        None => Some(None),
                        Some(store) => store
                            .lock()
                            .ok()
                            .and_then(|store| store.try_lock_thread_prompt(thread).ok().flatten())
                            .map(Some),
                    }
                };
                // The stop may be pressed at any point while the old turn is ending.
                if let Some(refused) = estop_refusal(cfg) {
                    return Break(refused);
                }
                if let Some(lock) = free {
                    // A concurrent copy may have been queued, or have run, during the wait.
                    // The journal answers for its own turns. Without it, ask the trace.
                    if let Some(refused) = accepted_steer() {
                        return Break(refused);
                    }
                    if !started_turn(None)
                        && prompt_id.is_some_and(|id| cfg.prompt_trace_store.snapshot(id, None).found)
                    {
                        return Break(error(409, "duplicate_request_id"));
                    }
                    return Continue(lock);
                }
                std::thread::sleep(POLL);
            }
            // The old turn is still stopping. Keep the message for the thread's next turn,
            // unless a concurrent copy of this request started a turn during the wait.
            if started_turn(cfg.running_prompt(thread).as_deref()) {
                return Continue(None);
            }
            if has_unsupported_steer_options(req) {
                return Break(error(409, "steer_options_unsupported"));
            }
            if let Some(refused) = estop_refusal(cfg) {
                return Break(refused);
            }
            let active = cfg.is_thread_prompt_active(thread);
            match cfg.prompt_steer_queue.enqueue_submission(
                thread, &req.prompt, now, keys.first().map(AsRef::as_ref), IdleDispatchMode::Queue, active,
            ) {
                Ok((item, count)) => Break(steer_receipt(cfg, thread, &item, count, active)),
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
