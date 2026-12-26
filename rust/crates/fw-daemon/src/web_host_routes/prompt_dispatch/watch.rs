//! Watch turns hold the thread prompt lock throughout claim, launch and recovery.
//! The inbox records the run before it can start. The run independently records
//! the parent and the digest of the claimed sequences.

use super::*;
use crate::{
    threads::{DelegateState, StoreError},
    wake_inbox::{AccountDispatch, InboxEvent},
};

const CONFIRMATION: &str = "auto_delegate_requires_confirmation";

fn unavailable() -> Response {
    error(503, "account_watch_dispatch_unavailable")
}

fn fingerprint(thread: &str, sequences: &[u64]) -> Result<String, Response> {
    crate::execution_journal::digest(&("account_watch", thread, sequences))
        .map_err(|_| unavailable())
}

pub(super) fn claim(
    batch: &[InboxEvent],
    config: Option<&WebHostConfig>,
    input: &mut Value,
    prompt_fingerprint: &mut Option<String>,
) -> Result<(), Response> {
    let cfg = config.ok_or_else(unavailable)?;
    let first = batch.first().ok_or_else(unavailable)?;
    let sequences: Vec<_> = batch.iter().map(|event| event.sequence).collect();
    let id = crate::threads::generate_id("del").map_err(|_| unavailable())?;
    *prompt_fingerprint = Some(fingerprint(&first.thread_id, &sequences)?);
    input["id"] = json!(id);
    cfg.prompt_wake_inbox
        .set_account_dispatch(batch, AccountDispatch::Worker { id, sequences })
        .map_err(|_| unavailable())
}

pub(super) fn hold_confirmation(
    batch: Option<&[InboxEvent]>,
    config: Option<&WebHostConfig>,
    response: Response,
) -> Response {
    if let Some((batch, cfg)) = batch.zip(config)
        && response.status == 409
        && serde_json::from_slice::<Value>(&response.body)
            .is_ok_and(|body| body["error"]["code"] == CONFIRMATION)
        && cfg
            .prompt_wake_inbox
            .set_account_dispatch(batch, AccountDispatch::AwaitingConfirmation)
            .is_err()
    {
        return unavailable();
    }
    response
}

/// A staggered run reserves its slot before the runner has accepted the task.
pub(super) fn confirmed(state: DelegateState) -> Result<(), Response> {
    match state {
        DelegateState::Starting => Err(error(503, "account_watch_delegate_starting")),
        DelegateState::Failed => Err(error(502, "runner_error")),
        DelegateState::Cancelled => Err(error(409, "account_watch_delegate_cancelled")),
        _ => Ok(()),
    }
}

/// Recover before routing a new turn, even if the thread was repinned or more
/// posts arrived. Only a missing or failed run permits another launch.
pub(in crate::web_host_routes) fn resume(
    config: Option<&WebHostConfig>,
    batch: &[InboxEvent],
    now: DateTime<Utc>,
) -> Option<Response> {
    let cfg = config?;
    let first = batch.first()?;
    let inbox = &cfg.prompt_wake_inbox;
    let dispatch = inbox.account_dispatch(first)?;
    let AccountDispatch::Worker { id, sequences } = dispatch else {
        return Some(error(409, CONFIRMATION));
    };
    let thread = &first.thread_id;
    let Some(store) = cfg
        .prompt_threads
        .as_ref()
        .and_then(|store| store.lock().ok())
    else {
        return Some(unavailable());
    };
    let worker = match store.get_delegate(&id) {
        Ok(worker) => worker,
        Err(StoreError::NotFound(_)) => return None,
        Err(_) => return Some(unavailable()),
    };
    let Ok(expected) = fingerprint(thread, &sequences) else {
        return Some(unavailable());
    };
    if worker.parent_thread_id != *thread || worker.prompt_fingerprint.as_ref() != Some(&expected) {
        return Some(unavailable());
    }
    if worker.state == DelegateState::Failed {
        return None;
    }
    if let Err(response) = confirmed(worker.state) {
        return Some(response);
    }
    let metadata = json!({
        "provider": worker.provider, "model": worker.model,
        APPLIED_WAKE_SEQUENCES_META_KEY: sequences,
    });
    if prompt_inputs::append_prompt_with_metadata(
        &store,
        thread,
        "assistant",
        &receipt(&worker),
        Some(metadata),
        now,
    )
    .is_err()
    {
        return Some(error(500, "thread_reply_save_failed"));
    }
    drop(store);
    inbox.mark_applied_to_prompt(&sequences.into_iter().collect());
    Some(json_response(200, &json!({"ok":true})))
}
