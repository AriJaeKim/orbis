//! Watch turns hold the thread prompt lock throughout claim, launch and recovery.
//! The inbox records the run before it can start. The run independently records
//! the parent and the digest of the claimed sequences.

use super::*;
use crate::{
    approval_inbox::ApprovalError,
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

pub(super) fn record_review(
    batch: Option<&[InboxEvent]>,
    config: Option<&WebHostConfig>,
    decision: DelegateReview<'_>,
) -> std::io::Result<()> {
    let (batch, cfg) = batch.zip(config)
        .ok_or_else(|| crate::storage::invalid("missing account review batch"))?;
    let dispatch = match decision {
        DelegateReview::NotificationPending(digest) => {
            AccountDispatch::NotificationPending { digest: digest.to_owned() }
        }
        DelegateReview::Requested => AccountDispatch::AwaitingConfirmation,
    };
    cfg.prompt_wake_inbox.set_account_dispatch(batch, Some(dispatch))
}

pub(super) fn launch_failed(
    batch: Option<&[InboxEvent]>,
    config: Option<&WebHostConfig>,
    response: Response,
) -> Response {
    let Some((batch, cfg)) = batch.zip(config) else {
        return response;
    };
    let inbox = &cfg.prompt_wake_inbox;
    let Some(first) = batch.first() else {
        return response;
    };
    // Never unwind a durable review decision, even if its notification failed.
    let Some(AccountDispatch::Worker { id, sequences }) = inbox.account_dispatch(first) else {
        return response;
    };
    let Some(store) = cfg.prompt_threads.as_ref().and_then(|s| s.lock().ok()) else {
        return response;
    };
    if !matches!(claimed_worker(&store, &id, &first.thread_id, &sequences), Ok(None)) {
        return response;
    }
    drop(store);
    if inbox.set_account_dispatch(batch, None).is_err() {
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
    let approvals = &policy.approvals;
    match approvals.retry_delegate_review_digest(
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
        DelegateState::Failed
            if worker.summary.as_deref() == Some(DelegateRun::UNCERTAIN_LAUNCH_SUMMARY) =>
        {
            Ok(format!(
                "Research worker {} may not have run. The daemon stopped during launch. Check Workers for details.",
                worker.id
            ))
        }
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

#[cfg(test)]
mod tests {
    use crate::approval_inbox::ApprovalInboxStore;
    use super::*;
    use crate::approval_inbox::{ApprovalDecision, DecisionInput};
    use crate::{auto_policy::DelegatePolicyInput, dispatch_eval::DispatchEvalRequest,
        storage::tests::TempDir, wake_inbox::WakeInbox};
    use std::sync::Arc;

    #[test]
    fn failed_final_hold_reopens_with_the_original_review_and_no_worker_claim() {
        recover_failed_hold(None);
    }

    #[test]
    fn decision_before_hold_recovery_does_not_reopen_the_review() {
        for decision in [ApprovalDecision::Approve, ApprovalDecision::Reject] {
            recover_failed_hold(Some(decision));
        }
    }

    fn recover_failed_hold(decision: Option<ApprovalDecision>) {
        let root = TempDir::new("fw-watch-hold");
        let open = || Arc::new(WakeInbox::open(root.path()).unwrap());
        let inbox = open();
        let cfg = WebHostConfig::new().with_prompt_wake_inbox(inbox.clone());
        let thread = "parent";
        let now = Utc::now();
        assert!(inbox.push_account_batch(&crate::storage::nonce().unwrap(), thread,
            &now.to_rfc3339(), vec![json!({
                "account":"example", "source":"x_watch", "source_kind":"github_atom",
                "id":"post", "title":"Review", "url":null,
            })]));
        let batch = inbox.pending_for_prompt(thread);
        let mut input = json!({});
        claim(&batch, Some(&cfg), &mut input, &mut None).unwrap();
        let policy = AutoPolicyStore::new(root.path());
        let task = DispatchEvalRequest::inferred("research", &[]);
        let prompt = "Review authentication with confidential context";
        let record = |decision: DelegateReview<'_>| {
            if matches!(decision, DelegateReview::Requested) {
                return Err(std::io::Error::other("hold write interrupted"));
            }
            record_review(Some(&batch), Some(&cfg), decision)
        };
        let context = DelegatePolicyInput { task: &task, risk_text: prompt, review: Some(&record) };
        let failure = policy.authorize_auto_delegate(thread, prompt, Some(context), || Ok(())).unwrap_err();
        assert_eq!(failure, (503, "account_watch_dispatch_unavailable"));
        let _ = launch_failed(Some(&batch), Some(&cfg), error(failure.0, failure.1));
        let approvals = ApprovalInboxStore::new(root.path());
        let original = approvals.list_pending().unwrap();
        assert_eq!(original.len(), 1);
        if let Some(decision) = decision {
            let input = DecisionInput {
                decision,
                revision: original[0].revision.clone(),
                attempt_id: "attempt".into(),
                actor: "operator".into(),
                note: None,
                action_sha256: None,
                response: None,
            };
            approvals.decide_approval(&original[0].id, &input, now.timestamp_millis()).unwrap();
        }

        let reopened = open();
        let cfg = WebHostConfig::new().with_prompt_wake_inbox(reopened.clone());
        assert_eq!(reopened.account_dispatch(&batch[0]), Some(AccountDispatch::NotificationPending {
            digest: ApprovalInboxStore::review_digest(prompt),
        }));
        for _ in 0..4 {
            assert_eq!(resume(Some(&cfg), &batch, Some(&policy), now).unwrap().status, 409);
        }
        assert_eq!(open().account_dispatch(&batch[0]), Some(AccountDispatch::AwaitingConfirmation));
        let pending = approvals.list_pending().unwrap();
        if let Some(decision) = decision {
            assert!(pending.is_empty());
            let saved = approvals.get(&original[0].id).unwrap();
            assert_eq!(saved.decided.unwrap().decision, decision);
            // A subsequent turn still requires its own review, even for the same prompt.
            let next = approvals.request_delegate_review_digest(
                thread, &ApprovalInboxStore::review_digest(prompt), now.timestamp_millis(),
            ).unwrap();
            assert_ne!(next.id, saved.id);
        } else {
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].id, original[0].id);
        }
        assert!(policy.authorize_auto_delegate(thread, "Adjust the palette", None, || Ok(())).is_ok());
    }

    #[test]
    fn interrupted_launch_receipt_preserves_uncertainty() {
        use crate::threads::{NewDelegate, NewThread};
        let root = TempDir::new("fw-watch-interrupted");
        let store = ThreadStore::open(root.path()).unwrap();
        let now = Utc::now();
        let parent = store.create_thread(NewThread {
            id: None, title: "Parent".into(), provider: "codex".into(),
            model: "test".into(), project_id: None,
        }, now).unwrap();
        let run = store.create_delegate(NewDelegate {
            id: None, parent_thread_id: parent.id, provider: "codex".into(),
            model: "test".into(), worktree: None,
        }, now).unwrap();
        store.record_launch_intent(&run.id).unwrap();
        store.reconcile_interrupted_runs(now).unwrap();
        let reply = receipt(&store.get_delegate(&run.id).unwrap()).unwrap();
        assert!(reply.contains(&run.id));
        assert!(reply.contains("may not have run"));
    }
}
