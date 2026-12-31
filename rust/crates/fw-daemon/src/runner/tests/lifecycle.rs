use super::*;

#[test]
fn stub_runner_emits_completion_events_for_parent_thread_wakeup() {
    let root = temp_root("fw-runner-wakeup");
    let store = ThreadStore::open(&root).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store, stub.clone());

    let (tx, rx) = mpsc::channel();
    svc.subscribe(Arc::new(ChannelSink::new(tx)));
    let recorder = Arc::new(RecordingSink::new());
    svc.subscribe(recorder.clone());

    let now = Utc::now();
    let parent = svc
        .create_thread(
            NewThread {
                id: Some("parent-main".into()),
                title: "Coordinator".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

    let (run, plan) = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-worker-1".into()),
                parent_thread_id: parent.id.clone(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                prompt: "Implement store".into(),
                worktree: Some("C:/wt/store".into()),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert_eq!(run.state, DelegateState::Working);
    assert_eq!(plan.program, "codex");
    assert_eq!(stub.recorded_plans().len(), 1);
    assert!(rx.try_recv().is_err());

    // Complete deterministically and verify persisted state + wakeup emission.
    let event = stub
        .finish_success("del-worker-1", "committed abc123")
        .unwrap();
    assert_eq!(event.parent_thread_id, "parent-main");
    assert_eq!(event.state, DelegateState::Completed);

    let received = rx.try_recv().expect("parent wakeup event");
    assert_eq!(received.run_id, "del-worker-1");
    assert_eq!(received.parent_thread_id, "parent-main");
    assert_eq!(received.summary.as_deref(), Some("committed abc123"));
    assert_eq!(recorder.for_parent("parent-main").len(), 1);
    assert_eq!(svc.wakeups_for_thread("parent-main").len(), 1);

    let persisted = svc.get_delegate("del-worker-1").unwrap();
    assert_eq!(persisted.state, DelegateState::Completed);
    assert_eq!(persisted.summary.as_deref(), Some("committed abc123"));

    // Second completion attempt is rejected.
    assert!(matches!(
        stub.finish_success("del-worker-1", "again"),
        Err(RunnerError::AlreadyTerminal(DelegateState::Completed))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stub_runner_cancel_and_immediate_completion_emit_once() {
    let root = temp_root("fw-runner-cancel");
    let store = ThreadStore::open(&root).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(store, stub.clone());
    let now = Utc::now();

    svc.create_thread(
        NewThread {
            id: Some("p1".into()),
            title: "Parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        now,
    )
    .unwrap();

    let (run, _) = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("d-cancel".into()),
                parent_thread_id: "p1".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                prompt: "Long job".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert_eq!(run.state, DelegateState::Working);

    let cancelled = svc
        .cancel_delegate("d-cancel", Some("user aborted".into()), now)
        .unwrap();
    assert_eq!(cancelled.state, DelegateState::Cancelled);
    assert_eq!(cancelled.summary.as_deref(), Some("user aborted"));
    // Idempotent second cancel does not emit a duplicate wakeup.
    let again = svc.cancel_delegate("d-cancel", None, now).unwrap();
    assert_eq!(again.state, DelegateState::Cancelled);
    assert_eq!(svc.wakeups_for_thread("p1").len(), 1);
    assert_eq!(
        svc.wakeups_for_thread("p1")[0].summary.as_deref(),
        Some("user aborted")
    );

    // Immediate completion mode completes synchronously and emits exactly once.
    stub.set_behavior(StubBehavior::CompleteImmediately {
        summary: "instant pass".into(),
    });
    let (fast, _) = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("d-fast".into()),
                parent_thread_id: "p1".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Quick check".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert_eq!(fast.state, DelegateState::Completed);
    assert_eq!(fast.summary.as_deref(), Some("instant pass"));
    assert_eq!(svc.wakeups_for_thread("p1").len(), 2);

    // Cancelling a completed delegate returns Conflict.
    assert!(matches!(
        svc.cancel_delegate("d-fast", None, now),
        Err(ServiceError::Conflict(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unconfigured_runner_fails_closed_without_persisting_delegate() {
    let root = temp_root("fw-runner-unconfigured");
    let store = ThreadStore::open(&root).unwrap();
    let svc = SessionService::without_runner(store);
    let now = Utc::now();

    svc.create_thread(
        NewThread {
            id: Some("p-unconf".into()),
            title: "Parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        now,
    )
    .unwrap();

    let err = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-never-created".into()),
                parent_thread_id: "p-unconf".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                prompt: "Do work".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap_err();
    assert!(matches!(err, ServiceError::RunnerUnconfigured));
    assert!(matches!(
        svc.get_delegate("del-never-created"),
        Err(ServiceError::NotFound(_))
    ));
    assert!(svc.wakeup_events().is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn terminal_completion_appends_parent_message_and_inbox_wake_exactly_once() {
    let root = temp_root("fw-runner-completion-wake");
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
    parent_thread(&svc, "p-wake");
    let inbox = svc.wake_inbox();

    let mut req = delegate_request("d-ok", "p-wake");
    req.worktree = Some("C:/wt/d-ok".into());
    svc.create_delegate(req, Utc::now()).unwrap();
    assert!(
        delegate_messages(&svc, "p-wake").is_empty(),
        "no message while working"
    );
    assert_eq!(inbox.latest_sequence(), 0);

    stub.finish_success("d-ok", "committed abc123").unwrap();
    let messages = delegate_messages(&svc, "p-wake");
    assert_eq!(messages.len(), 1);
    let message = &messages[0];
    assert!(
        message
            .content
            .starts_with("[delegate completed] d-ok (codex/gpt-5.3-codex)"),
        "{}",
        message.content
    );
    assert!(message.content.contains("worktree: C:/wt/d-ok"));
    assert!(message.content.ends_with("committed abc123"));
    assert_eq!(message.finish_reason.as_deref(), Some("delegate_completed"));

    let events = inbox.events_for("p-wake");
    assert_eq!(events.len(), 1);
    let payload = &events[0].payload;
    assert_eq!(events[0].kind, KIND_DELEGATE_COMPLETION);
    assert_eq!(payload["run_id"], "d-ok");
    assert_eq!(payload["state"], "completed");
    assert_eq!(payload["succeeded"], true);
    assert_eq!(payload["summary"], "committed abc123");
    assert_eq!(payload["worktree"], "C:/wt/d-ok");
    assert_eq!(payload["message_id"], message.id.as_str());

    // Duplicate terminal delivery stays idempotent.
    assert!(stub.finish_success("d-ok", "again").is_err());
    assert_eq!(delegate_messages(&svc, "p-wake").len(), 1);
    assert_eq!(inbox.events_for("p-wake").len(), 1);

    // Failure and cancellation wake the parent too, with exit details.
    svc.create_delegate(delegate_request("d-bad", "p-wake"), Utc::now())
        .unwrap();
    stub.finish_failure("d-bad", "exit status 2").unwrap();
    svc.create_delegate(delegate_request("d-stop", "p-wake"), Utc::now())
        .unwrap();
    svc.cancel_delegate("d-stop", Some("user aborted".into()), Utc::now())
        .unwrap();
    let events = inbox.events_for("p-wake");
    assert_eq!(events.len(), 3);
    assert_eq!(events[1].payload["state"], "failed");
    assert_eq!(events[1].payload["succeeded"], false);
    assert_eq!(events[1].payload["summary"], "exit status 2");
    assert!(events[1].payload["worktree"].is_null());
    assert_eq!(events[2].payload["state"], "cancelled");
    assert_eq!(events[2].payload["succeeded"], false);
    assert_eq!(events[2].payload["summary"], "user aborted");
    let finish: Vec<_> = delegate_messages(&svc, "p-wake")
        .into_iter()
        .map(|m| m.finish_reason.unwrap())
        .collect();
    assert_eq!(
        finish,
        vec![
            "delegate_completed",
            "delegate_failed",
            "delegate_cancelled"
        ]
    );
    assert!(inbox.events_for("other-thread").is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn completion_wake_summary_is_bounded() {
    let root = temp_root("fw-runner-completion-bounded");
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
    parent_thread(&svc, "p-big");
    svc.create_delegate(delegate_request("d-big", "p-big"), Utc::now())
        .unwrap();
    let long = "é".repeat(MAX_WAKE_SUMMARY_BYTES);
    stub.finish_success("d-big", &long).unwrap();
    let events = svc.wake_inbox().events_for("p-big");
    let summary = events[0].payload["summary"].as_str().unwrap();
    assert!(summary.len() <= MAX_WAKE_SUMMARY_BYTES + "\n[truncated]".len());
    assert!(summary.ends_with("[truncated]"));
    let messages = delegate_messages(&svc, "p-big");
    assert!(messages[0].content.ends_with("[truncated]"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn intentional_exits_are_terminal_and_survive_reopen() {
    let root = temp_root("fw-runner-intentional-exits");
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
    parent_thread(&svc, "parent");
    for (id, summary, expected) in [
        (
            "blocked",
            "BLOCKED: waiting for input",
            DelegateState::Blocked,
        ),
        (
            "unchanged",
            "NO_CHANGE\nalready fixed",
            DelegateState::NoChange,
        ),
        (
            "ordinary",
            "Discuss BLOCKED cases",
            DelegateState::Completed,
        ),
        ("failed", "NO_CHANGE", DelegateState::Failed),
        ("disabled", "BLOCKED", DelegateState::Completed),
    ] {
        if id == "disabled" {
            crate::toggles::ToggleStore::new(&root)
                .apply_patch(
                    &serde_json::from_str(
                        r#"{"safety_guardrails":{"mutation_and_drift_canaries":false}}"#,
                    )
                    .unwrap(),
                    Utc::now().timestamp_millis(),
                )
                .unwrap();
        }
        svc.create_delegate(delegate_request(id, "parent"), Utc::now())
            .unwrap();
        if id == "failed" {
            stub.finish_failure(id, summary).unwrap();
        } else {
            assert_eq!(stub.finish_success(id, summary).unwrap().state, expected);
        }
        let events = svc.wakeup_events();
        let event = events.last().unwrap();
        assert_eq!(event.state, expected);
        let payload = completion_payload(event, None, None);
        assert_eq!(payload["state"], expected.as_str());
        assert_eq!(
            payload["succeeded"],
            matches!(expected, DelegateState::Completed | DelegateState::NoChange)
        );
        let run = ThreadStore::open(&root).unwrap().get_delegate(id).unwrap();
        assert_eq!(run.state, expected);
        assert!(run.state.is_terminal());
        assert!(!run.state.can_transition_to(DelegateState::Working));
        assert!(matches!(
            svc.cancel_delegate(id, None, Utc::now()),
            Err(ServiceError::Conflict(_))
        ));
    }
}

#[test]
fn intentional_exits_only_consider_final_successful_cli_replies() {
    let sink = RecordingSink::new();
    let codex = r#"{"type":"item.completed","item":{"type":"agent_message","text":"BLOCKED"}}
{"type":"item.completed","item":{"type":"agent_message","text":"NO_CHANGE: already fixed"}}"#;
    assert_eq!(
        sink.successful_state("codex", codex),
        DelegateState::Completed
    );
    assert_eq!(
        sink.successful_state(
            "codex",
            &format!("{codex}\n{{\"type\":\"turn.completed\"}}")
        ),
        DelegateState::NoChange
    );
    assert_eq!(
        sink.successful_state(
            "claude",
            r#"{"type":"result","subtype":"success","result":"BLOCKED"}"#
        ),
        DelegateState::Blocked
    );
    assert_eq!(
        sink.successful_state("agy", r#"{"status":"SUCCESS","response":"NO_CHANGE"}"#),
        DelegateState::NoChange
    );
    assert_eq!(
        sink.successful_state("agy", r#"{"status":"ERROR","response":"NO_CHANGE"}"#),
        DelegateState::Completed
    );
}
