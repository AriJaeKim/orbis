//! Watch turns hold the thread prompt lock throughout claim, launch and recovery.
//! The inbox records the run before it can start. The run independently records
//! the parent and the digest of the claimed sequences.

use super::*;
use crate::{
    approval_inbox::{ApprovalError, ApprovalInboxStore},
    auto_policy::DelegateReview,
    threads::{DelegateRun, DelegateState, StoreError, ThreadStore},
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
        .set_account_dispatch(batch, Some(AccountDispatch::Worker { id, sequences }))
        .map_err(|_| unavailable())
}

/// Only absence or a verified launch rejection makes these posts available again.
fn claimed_worker(
    store: &ThreadStore,
    id: &str,
    thread: &str,
    sequences: &[u64],
) -> Result<Option<DelegateRun>, Response> {
    let (worker, failed_to_start) = match store.delegate_launch_status(id) {
        Ok(status) => status,
        Err(StoreError::NotFound(_)) => return Ok(None),
        Err(_) => return Err(unavailable()),
    };
    let expected = fingerprint(thread, sequences)?;
    if worker.parent_thread_id != thread || worker.prompt_fingerprint.as_ref() != Some(&expected) {
        return Err(unavailable());
    }
    Ok((!failed_to_start).then_some(worker))
}

pub(super) fn launch_failed(
    batch: Option<&[InboxEvent]>,
    config: Option<&WebHostConfig>,
    review: Option<DelegateReview>,
    response: Response,
) -> Response {
    let Some((batch, cfg)) = batch.zip(config) else {
        return response;
    };
    let inbox = &cfg.prompt_wake_inbox;
    let dispatch = match review {
        Some(DelegateReview::Requested) => Some(AccountDispatch::AwaitingConfirmation),
        Some(DelegateReview::NotificationPending(digest)) => {
            Some(AccountDispatch::NotificationPending { digest })
        }
        None => {
            // A transport error can arrive after the worker started. Preserve the
            // claim unless the run store positively rules that out.
            let Some(first) = batch.first() else {
                return response;
            };
            let Some(AccountDispatch::Worker { id, sequences }) = inbox.account_dispatch(first)
            else {
                return response;
            };
            let Some(store) = cfg.prompt_threads.as_ref().and_then(|s| s.lock().ok()) else {
                return response;
            };
            if !matches!(
                claimed_worker(&store, &id, &first.thread_id, &sequences),
                Ok(None)
            ) {
                return response;
            }
            None
        }
    };
    if inbox.set_account_dispatch(batch, dispatch).is_err() {
        return unavailable();
    }
    response
}

fn retry_notification(
    inbox: &crate::wake_inbox::WakeInbox,
    batch: &[InboxEvent],
    policy: Option<&AutoPolicyStore>,
    digest: &str,
    now: DateTime<Utc>,
) -> Response {
    let Some(policy) = policy else {
        return unavailable();
    };
    let approvals = ApprovalInboxStore::new(policy.state_dir());
    match approvals.request_delegate_review_digest(
        &batch[0].thread_id,
        digest,
        now.timestamp_millis(),
    ) {
        Ok(_) => (),
        Err(ApprovalError::QueueFull) => return error(429, "approval_inbox_full"),
        Err(_) => return error(503, "approval_inbox_unavailable"),
    }
    // Later arrivals are outside this denial, even when there is room for them.
    let count = batch.iter().take_while(|ev| matches!(
        inbox.account_dispatch(ev), Some(AccountDispatch::NotificationPending { digest: ref saved }) if saved == digest
    )).count();
    if inbox
        .set_account_dispatch(&batch[..count], Some(AccountDispatch::AwaitingConfirmation))
        .is_err()
    {
        return unavailable();
    }
    error(409, CONFIRMATION)
}

/// A staggered run reserves its slot before the runner has accepted the task.
pub(super) fn receipt(worker: &crate::threads::DelegateRun) -> Result<String, Response> {
    match worker.state {
        DelegateState::Starting => Err(error(503, "account_watch_delegate_starting")),
        DelegateState::Failed => Ok(format!(
            "Research worker {} failed after launch. Check Workers for details.",
            worker.id
        )),
        DelegateState::Cancelled => Ok(format!("Research worker {} was cancelled.", worker.id)),
        _ => Ok(super::receipt(worker)),
    }
}

/// Recover before routing a new turn, even if the thread was repinned or more
/// posts arrived. Only a missing run or a proven startup failure permits retry.
pub(in crate::web_host_routes) fn resume(
    config: Option<&WebHostConfig>,
    batch: &[InboxEvent],
    policy: Option<&AutoPolicyStore>,
    now: DateTime<Utc>,
) -> Option<Response> {
    let cfg = config?;
    let first = batch.first()?;
    let inbox = &cfg.prompt_wake_inbox;
    let dispatch = inbox.account_dispatch(first)?;
    let (id, sequences) = match dispatch {
        AccountDispatch::Worker { id, sequences } => (id, sequences),
        AccountDispatch::NotificationPending { digest } => {
            return Some(retry_notification(inbox, batch, policy, &digest, now));
        }
        AccountDispatch::AwaitingConfirmation => return Some(error(409, CONFIRMATION)),
    };
    let thread = &first.thread_id;
    let Some(store) = cfg
        .prompt_threads
        .as_ref()
        .and_then(|store| store.lock().ok())
    else {
        return Some(unavailable());
    };
    let worker = match claimed_worker(&store, &id, thread, &sequences) {
        Ok(Some(worker)) => worker,
        Ok(None) => {
            drop(store);
            let count = batch
                .iter()
                .take_while(|ev| sequences.contains(&ev.sequence))
                .count();
            return inbox
                .set_account_dispatch(&batch[..count], None)
                .err()
                .map(|_| unavailable());
        }
        Err(response) => return Some(response),
    };
    let reply = match receipt(&worker) {
        Ok(reply) => reply,
        Err(response) => return Some(response),
    };
    let metadata = json!({
        "provider": worker.provider, "model": worker.model,
        APPLIED_WAKE_SEQUENCES_META_KEY: sequences,
    });
    if prompt_inputs::append_prompt_with_metadata(
        &store,
        thread,
        "assistant",
        &reply,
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
