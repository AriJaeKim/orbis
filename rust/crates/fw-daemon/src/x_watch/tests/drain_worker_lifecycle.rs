use super::*;
use crate::{
    approval_inbox::{ApprovalInboxStore, MAX_PENDING_APPROVALS},
    http::PromptDelegation,
    wake_inbox::{AccountDispatch, MessageKind, MessageUrgency, NewMessage},
    web_host_routes::respond_with_delegation,
};

impl Fixture {
    pub(super) fn interactive(&self, force_inline: bool) {
        let mut web = WebHostConfig::new()
            .with_prompt_executor(self.inline.clone())
            .with_prompt_threads(self.sessions.thread_store())
            .with_prompt_wake_inbox(self.sessions.wake_inbox())
            .with_managed_policy_path(self.sessions.managed_policy_path.clone());
        web.task_routing_toggles = self.ctx.web.task_routing_toggles.clone();
        let mut body =
            json!({"thread_id": ID, "prompt": "Read the queued posts.", "record_in_thread": true});
        if force_inline {
            body["delegate_mode"] = json!("off");
        }
        let response = respond_with_delegation(
            None,
            body.to_string().as_bytes(),
            &Snapshot {
                status: &self.ctx.status,
                providers: &self.ctx.providers,
            },
            Some(&web),
            self.ctx.auto_policy.as_ref(),
            None,
            None,
            None,
            Utc::now(),
            Some(PromptDelegation {
                sessions: &self.sessions,
                live: Some(&delegate_guards::healthy()),
                telemetry: None,
                balancer: None,
            }),
        );
        assert_eq!(
            response.status,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
    }

    fn sensitive(&self) {
        push_items(
            &self.sessions.wake_inbox(),
            ID,
            vec![(
                "example",
                "sensitive".into(),
                "Deploy to production",
                "https://example.com".into(),
            )],
        );
    }
}

#[test]
fn working_failure_and_cancellation_after_lost_receipt_are_terminal() {
    for cancel in [false, true] {
        let f = Fixture::new("auto", "auto", true);
        let id = missing_receipt(&f);
        assert_eq!(
            f.sessions.get_delegate(&id).unwrap().state,
            DelegateState::Working
        );
        if cancel {
            f.sessions.cancel_delegate(&id, None, Utc::now()).unwrap();
        } else {
            f.runner.finish_failure(&id, "stopped after work").unwrap();
        }
        let store = ThreadStore::open(f.ctx.auto_policy.as_ref().unwrap().state_dir()).unwrap();
        assert!(!store.delegate_launch_status(&id).unwrap().1);
        f.queue(1);
        let drainer = AccountWatchDrainer::new();
        assert_eq!(f.drain(&drainer), DrainOutcome::Delivered { remaining: 1 });
        assert_eq!(f.runner.recorded_runs().len(), 1);
        let thread = store.get_thread(ID).unwrap();
        let receipt = thread.messages.last().unwrap();
        assert_eq!(receipt.role, "assistant");
        assert!(receipt.content.contains(&id));
        assert!(receipt.content.contains(if cancel {
            "cancelled"
        } else {
            "failed after launch"
        }));
        assert_eq!(f.drain(&drainer), DrainOutcome::Delivered { remaining: 0 });
        assert_eq!(f.runner.recorded_runs().len(), 2);
    }
}

#[test]
fn monitor_failure_keeps_the_claim_until_a_receipt_is_saved() {
    let f = Fixture::new("auto", "auto", true);
    f.queue(1);
    f.launch.fail_monitor.store(true, Ordering::Relaxed);
    let inbox = f.sessions.wake_inbox();
    let post = inbox.pending_for_prompt(ID).remove(0);
    let drainer = AccountWatchDrainer::new();
    assert_eq!(f.drain(&drainer), DrainOutcome::Failed {
        status: 502, code: "runner_error".into(),
    });
    let id = f.runner.recorded_runs()[0].run_id.clone();
    assert_eq!(inbox.account_dispatch(&post), Some(AccountDispatch::Worker {
        id: id.clone(), sequences: vec![post.sequence],
    }));
    assert!(!inbox.pending_for_prompt(ID).contains(&post));
    assert_eq!(f.drain(&drainer), DrainOutcome::Delivered { remaining: 0 });
    assert_eq!(f.runner.recorded_runs().len(), 1);
    let thread = f.sessions.get_thread(ID).unwrap();
    let receipt = thread.messages.last().unwrap();
    assert!(receipt.content.contains(&id));
    assert_eq!(receipt.metadata.as_ref().unwrap()[APPLIED_WAKE_SEQUENCES_META_KEY],
        json!([post.sequence]));
}

#[test]
fn synchronous_worker_failure_is_not_a_rejected_start() {
    let f = Fixture::new("auto", "auto", true);
    f.runner.set_behavior(StubBehavior::FailImmediately {
        summary: "failed after acceptance".into(),
    });
    f.queue(1);
    assert_eq!(
        f.drain(&AccountWatchDrainer::new()),
        DrainOutcome::Delivered { remaining: 0 }
    );
    assert_eq!(
        f.drain(&AccountWatchDrainer::new()),
        DrainOutcome::NothingPending
    );
    assert_eq!(f.runner.recorded_runs().len(), 1);
    assert!(
        f.sessions
            .get_thread(ID)
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content
            .contains("failed after launch")
    );
}

#[test]
fn inline_turn_cannot_take_a_staggered_ml_batch_and_cancellation_releases_the_queue() {
    let mut f = Fixture::new("auto", "auto", true);
    for other in ["antigravity", "claude"] {
        f.ctx.providers[other]["enabled"] = json!(false);
        std::sync::Arc::make_mut(&mut f.ctx.status)["meters"][other]["enabled"] = json!(false);
    }
    let inbox = f.sessions.wake_inbox();
    let post = |id: &str| {
        push_items(
            &inbox,
            ID,
            vec![(
                "example",
                id.into(),
                "Qwen embeddings",
                format!("https://example.com/{id}"),
            )],
        )
    };
    f.launch.stagger.store(30_000, Ordering::Relaxed);
    let drainer = AccountWatchDrainer::new();
    post("first");
    assert_eq!(f.drain(&drainer), DrainOutcome::Delivered { remaining: 0 });
    f.runner
        .finish_success(&f.runner.recorded_runs()[0].run_id, "Done")
        .unwrap();
    post("waiting");
    assert_eq!(
        f.drain(&drainer),
        DrainOutcome::Failed {
            status: 503,
            code: "account_watch_delegate_starting".into(),
        }
    );
    let pending = inbox.pending_account_watch_for_thread_fresh(ID).unwrap();
    let Some(AccountDispatch::Worker { id, .. }) = inbox.account_dispatch(&pending[0]) else {
        panic!("missing worker")
    };
    assert!(!inbox.has_pending_ml_account_watch(ID, "claude", None, true));
    f.interactive(true);
    assert_eq!(f.inline.calls().len(), 1);
    assert!(!f.inline.calls()[0].prompt.contains("example.com/waiting"));
    assert_eq!(
        inbox.pending_account_watch_for_thread_fresh(ID).unwrap(),
        pending
    );
    assert_eq!(
        f.sessions
            .cancel_delegate(&id, None, Utc::now())
            .unwrap()
            .state,
        DelegateState::Cancelled
    );
    f.queue(1);
    assert_eq!(f.drain(&drainer), DrainOutcome::Delivered { remaining: 1 });
    assert!(
        f.sessions
            .get_thread(ID)
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content
            .contains("cancelled")
    );
    assert_eq!(f.runner.recorded_runs().len(), 1);
    f.launch.stagger.store(0, Ordering::Relaxed);
    assert_eq!(f.drain(&drainer), DrainOutcome::Delivered { remaining: 0 });
}

#[test]
fn approval_retry_uses_the_same_fingerprint_as_the_denied_prompt_with_history() {
    let approval = |history: &str, retry: bool| {
        let f = Fixture::new("auto", "auto", true);
        let policy = f.ctx.auto_policy.as_ref().unwrap();
        let approvals = ApprovalInboxStore::new(policy.state_dir());
        let store = f.sessions.thread_store();
        let append = |text: &str| {
            store
                .lock()
                .unwrap()
                .append_message(
                    ID,
                    crate::threads::NewMessage {
                        id: None,
                        role: "user".into(),
                        content: text.into(),
                        partial: false,
                        finish_reason: None,
                    },
                    now(),
                )
                .unwrap();
        };
        append(history);
        f.sensitive();
        if retry {
            let path = approvals.path();
            fs::write(&path, "{bad").unwrap();
            assert_eq!(
                f.drain(&AccountWatchDrainer::new()),
                DrainOutcome::Failed {
                    status: 503,
                    code: "approval_inbox_unavailable".into()
                }
            );
            append("New context after the decision");
            fs::rename(&path, path.with_extension("bad")).unwrap();
        }
        assert_eq!(
            f.drain(&AccountWatchDrainer::new()),
            DrainOutcome::Blocked("auto_delegate_requires_confirmation".into())
        );
        let mut records = approvals.list_pending().unwrap();
        assert_eq!(records.len(), 1);
        records.pop().unwrap().summary
    };
    let immediate = approval("Follow up on the first article", false);
    assert_ne!(immediate, approval("Review the second article", false));
    assert_eq!(immediate, approval("Follow up on the first article", true));
}

#[test]
fn failed_approval_notification_retries_without_new_denials() {
    for full in [false, true] {
        let f = Fixture::new("auto", "auto", true);
        let policy = f.ctx.auto_policy.as_ref().unwrap();
        let approvals = ApprovalInboxStore::new(policy.state_dir());
        let path = approvals.path();
        let seed = approvals
            .request_delegate_review_digest(
                "other",
                &ApprovalInboxStore::review_digest("seed"),
                f.ctx.now.timestamp_millis(),
            )
            .unwrap();
        let original = fs::read(&path).unwrap();
        if full {
            let mut file: Value = serde_json::from_slice(&original).unwrap();
            file["items"] = json!(
                (0..MAX_PENDING_APPROVALS)
                    .map(|i| {
                        let mut copy = seed.clone();
                        copy.id = format!("{}-{i}", seed.id);
                        copy
                    })
                    .collect::<Vec<_>>()
            );
            fs::write(&path, file.to_string()).unwrap();
        } else {
            fs::write(&path, "{bad").unwrap();
        }
        f.sensitive();
        for _ in 0..4 {
            let (status, code) = if full {
                (429, "approval_inbox_full")
            } else {
                (503, "approval_inbox_unavailable")
            };
            assert_eq!(
                f.drain(&AccountWatchDrainer::new()),
                DrainOutcome::Failed {
                    status,
                    code: code.into()
                }
            );
        }
        assert_eq!(f.sessions.get_thread(ID).unwrap().messages.len(), 1);
        fs::write(&path, original).unwrap();
        assert_eq!(
            f.drain(&AccountWatchDrainer::new()),
            DrainOutcome::Blocked("auto_delegate_requires_confirmation".into())
        );
        assert_eq!(approvals.list_pending().unwrap().len(), 2);
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("Deploy to production")
        );
        assert!(
            policy
                .authorize_auto_delegate(ID, "Summarize this article", None, || Ok(()))
                .is_ok()
        );
        assert!(f.runner.recorded_runs().is_empty() && f.inline.calls().is_empty());
    }
}

#[test]
fn held_thread_reconciles_a_lost_ack_before_handling_new_posts() {
    let f = Fixture::new("auto", "auto", true);
    let inbox = f.sessions.wake_inbox();
    f.sensitive();
    assert!(matches!(
        f.drain(&AccountWatchDrainer::new()),
        DrainOutcome::Blocked(_)
    ));
    let path = f
        .ctx
        .auto_policy
        .as_ref()
        .unwrap()
        .state_dir()
        .join("account-wake-events.json");
    let held = fs::read(&path).unwrap();
    f.interactive(false);
    assert_eq!(f.inline.calls().len(), 1);
    // Simulate loss of just the sidecar acknowledgement, preserving the durable reply.
    fs::write(&path, held).unwrap();
    let drainer = AccountWatchDrainer::new();
    assert_eq!(
        inbox
            .pending_account_watch_for_thread_fresh(ID)
            .unwrap()
            .len(),
        1
    );
    let (_candidate, _guard) = drainer.try_claim_at(&inbox, Instant::now(), false).unwrap();
    assert_eq!(f.drain(&drainer), DrainOutcome::NothingPending);
    assert!(!inbox.has_account_hold(ID));
    assert!(f.runner.recorded_runs().is_empty());
    f.queue(1);
    assert_eq!(f.drain(&drainer), DrainOutcome::Delivered { remaining: 0 });
}

#[test]
fn mailbox_delivery_and_ml_preflight_share_the_same_window() {
    let f = Fixture::new("claude", "claude-sonnet-5-5", true);
    let inbox = f.sessions.wake_inbox();
    for i in 0..15 {
        inbox.push(
            ID,
            crate::wake_inbox::KIND_PR_UPDATE,
            json!({"number":i}),
            now().to_rfc3339(),
        );
    }
    inbox
        .send_message(
            NewMessage {
                from: "orbis:main-console".into(),
                to: format!("orbis:{ID}"),
                kind: MessageKind::Note,
                urgency: MessageUrgency::Queue,
                subject: "mail at the boundary".into(),
                body: "read me".into(),
                refs: vec![],
                reply_to: None,
                ml_tainted: false,
                operator_originated: false,
                dedupe_key: None,
            },
            Utc::now(),
        )
        .unwrap();
    push_items(
        &inbox,
        ID,
        vec![(
            "example",
            "ml".into(),
            "Qwen embeddings",
            "https://example.com/ml".into(),
        )],
    );
    assert!(!inbox.has_pending_ml_account_watch(ID, "claude", None, true));
    f.interactive(false);
    let calls = f.inline.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].prompt.contains("mail at the boundary"));
    assert!(!calls[0].prompt.contains("Qwen embeddings"));
    assert!(inbox.has_pending_ml_account_watch(ID, "claude", None, true));
}
