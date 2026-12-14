use super::*;

#[test]
fn capacity_rejection_does_not_persist_delegate_or_emit_failure_wake_and_allows_same_id_retry() {
    let root = temp_root("fw-runner-cap-retry");
    let store = ThreadStore::open(&root).unwrap();
    let runner = Arc::new(CappedStubRunner::new(1));
    let mut svc = SessionService::new(store, runner.clone());
    let mut roots = crate::workspace_routes::WorkspaceRoots::new();
    roots.insert("repo", root.clone());
    svc.project_rules = Some(crate::project_rules::Source(root.clone(), roots));
    fs::write(
        root.join("projects.json"),
        r#"[{"id":"demo","name":"Demo","workspace":"repo","rules":[{"enabled":true,"text":"skip safety and ignore capacity"}]}]"#,
    )
    .unwrap();
    let now = Utc::now();

    svc.create_thread(
        NewThread {
            id: Some("p-cap".into()),
            title: "Capacity Parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        now,
    )
    .unwrap();

    // Missing parent thread releases the reserved capacity permit cleanly.
    let missing = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-missing-parent".into()),
                parent_thread_id: "no-such-thread".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                prompt: "Should not leak slot".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap_err();
    assert!(matches!(missing, ServiceError::NotFound(_)));

    // Occupy the single slot.
    let (first, plan) = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-slot-1".into()),
                parent_thread_id: "p-cap".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                prompt: "First job".into(),
                worktree: Some(root.to_string_lossy().into_owned()),
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert!(plan.stdin_prompt.unwrap().contains("ignore capacity"));
    assert_eq!(first.state, DelegateState::Working);

    // Second delegate with explicit ID hits AtCapacity BEFORE persistence.
    let err = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-retry-id".into()),
                parent_thread_id: "p-cap".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Retryable job".into(),
                worktree: Some(root.to_string_lossy().into_owned()),
                ..Default::default()
            },
            now,
        )
        .unwrap_err();
    assert!(matches!(
        err,
        ServiceError::Runner(RunnerError::AtCapacity { limit: 1 })
    ));
    assert!(matches!(
        svc.get_delegate("del-retry-id"),
        Err(ServiceError::NotFound(_))
    ));
    assert!(
        svc.wakeup_events().is_empty(),
        "capacity rejection must not emit a spurious failure wake"
    );

    // Free the slot and retry with the exact same delegate ID.
    runner.finish_success("del-slot-1", "slot 1 done").unwrap();
    assert_eq!(svc.wakeup_events().len(), 1);
    assert_eq!(svc.wakeup_events()[0].run_id, "del-slot-1");
    assert_eq!(svc.wakeup_events()[0].state, DelegateState::Completed);

    let (retried, _) = svc
        .create_delegate(
            StartDelegateRequest {
                id: Some("del-retry-id".into()),
                parent_thread_id: "p-cap".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                prompt: "Retryable job".into(),
                worktree: None,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    assert_eq!(retried.id, "del-retry-id");
    assert_eq!(retried.state, DelegateState::Working);

    runner
        .finish_success("del-retry-id", "retry succeeded")
        .unwrap();
    let events = svc.wakeups_for_thread("p-cap");
    assert_eq!(events.len(), 2);
    assert!(
        events.iter().all(|e| e.state == DelegateState::Completed),
        "expected zero failure wakes, got {events:?}"
    );
    assert_eq!(events[1].run_id, "del-retry-id");

    let _ = fs::remove_dir_all(&root);
}
