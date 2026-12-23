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

#[test]
fn saved_stream_limit_serializes_admission_across_parents_and_releases_on_completion() {
    check_concurrent_admission(false, false, false);
}

#[test]
fn dispatch_delegates_share_stream_limit_across_independent_stores() {
    check_concurrent_admission(false, false, true);
}

#[test]
fn provider_stream_limit_serializes_concurrent_starts_across_parents() {
    check_concurrent_admission(true, false, false);
    check_concurrent_admission(true, false, true);
}

#[test]
fn dispatch_provider_pacing_cap_wins_over_larger_stream_limit() {
    check_concurrent_admission(true, true, false);
}

fn check_concurrent_admission(provider_limit: bool, pacing: bool, independent: bool) {
    use crate::toggles::{TogglePatch, ToggleStore};
    use std::sync::Barrier;

    let root = temp_root("fw-delegate-streams");
    let runner = Arc::new(CappedStubRunner::new(8));
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone());
    let toggles = ToggleStore::new(&root);
    let set = |streams: &str, agents: &str| {
        let patch: TogglePatch = serde_json::from_value(serde_json::json!({
            "auto_delegation": {
                "enabled": true, "mode": "smart", "max_streams": streams, "agent_count": agents
            }
        })).unwrap();
        toggles.apply_patch(&patch, 1).unwrap();
    };
    if provider_limit {
        set("8", "9");
        let patch = serde_json::from_value(serde_json::json!({
            "provider_granularity": {"openai": {"stream_limit": if pacing { 4 } else { 1 }}},
            "provider_pacing": {"codex": {"max_streams": if pacing { 1 } else { 4 }}}
        })).unwrap();
        toggles.apply_patch(&patch, 2).unwrap();
    } else {
        set("1", "9");
    }
    parent_thread(&svc, "first");
    parent_thread(&svc, "second");
    let peer = independent.then(|| SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone()));
    let barrier = Barrier::new(2);
    let start = |svc: &SessionService, id, parent| {
        barrier.wait();
        svc.create_delegate(delegate_request(id, parent), Utc::now())
    };
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| start(&svc, "a", "first"));
        let b = start(peer.as_ref().unwrap_or(&svc), "b", "second");
        (a.join().unwrap(), b)
    });
    let (winner, rejected, retry) = match (a, b) {
        (Ok((run, _)), Err(err)) => (run, err, delegate_request("b", "second")),
        (Err(err), Ok((run, _))) => (run, err, delegate_request("a", "first")),
        _ => panic!("exactly one delegate must be admitted"),
    };
    assert!(matches!(rejected, ServiceError::Runner(RunnerError::AtCapacity { limit: 1 })));
    assert!(svc.wakeup_events().is_empty());
    runner.finish_success(&winner.id, "done").unwrap();
    svc.create_delegate(retry, Utc::now()).unwrap();

    if provider_limit {
        let mut other = delegate_request("other", "first");
        other.provider = "claude".into();
        other.model = "claude-sonnet-4-5".into();
        svc.create_delegate(other, Utc::now()).unwrap();
        let _ = fs::remove_dir_all(&root);
        return;
    }

    // One agent per prompt is not a global concurrency limit.
    for (streams, id) in [("2", "c"), ("auto", "d"), ("unlimited", "e"), ("64", "f")] {
        set(streams, "1");
        svc.create_delegate(delegate_request(id, "first"), Utc::now()).unwrap();
    }
    set("2", "64");
    assert!(matches!(
        svc.create_delegate(delegate_request("g", "second"), Utc::now()),
        Err(ServiceError::Runner(RunnerError::AtCapacity { limit: 2 }))
    ));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn slot_refill_never_admits_a_partial_stream_scan() {
    let root = crate::storage::tests::TempDir::new("refill-stream-scan");
    let svc = SessionService::new(ThreadStore::open(root.path()).unwrap(), Arc::new(StubAgentRunner::new()));
    parent_thread(&svc, "parent");
    for id in ["one", "two"] {
        svc.create_delegate(delegate_request(id, "parent"), Utc::now()).unwrap();
    }
    let toggles = crate::toggles::ToggleStore::new(root.path());
    let patch = serde_json::from_value(serde_json::json!({
        "auto_delegation": {"enabled": true, "mode": "smart", "max_streams": "1", "agent_count": "9"}
    })).unwrap();
    toggles.apply_patch(&patch, 1).unwrap();
    let result = SessionService::check_stream_limits(
        &svc.thread_store().lock().unwrap(), &toggles.load().unwrap(), "codex",
        Some(&mut |_, _| panic!("blocked scan must not report partial occupancy")),
    );
    assert!(matches!(result, Err(ServiceError::Runner(RunnerError::AtCapacity { limit: 1 }))));
}

#[test]
fn estop_blocks_new_delegates_and_preserves_running_completion() {
    let root = crate::storage::tests::TempDir::new("estop-delegates");
    let runner = Arc::new(CappedStubRunner::new(1));
    let svc = SessionService::new(ThreadStore::open(root.path()).unwrap(), runner.clone());
    let now = Utc::now();
    svc.create_thread(NewThread {
        id: Some("parent".into()), title: "Parent".into(),
        provider: "codex".into(), model: "gpt-5.3-codex".into(), project_id: None,
    }, now).unwrap();
    let start = |id: &str| svc.create_delegate(StartDelegateRequest {
        id: Some(id.into()), parent_thread_id: "parent".into(),
        provider: "codex".into(), model: "gpt-5.3-codex".into(),
        prompt: "Example task".into(), ..Default::default()
    }, now);
    start("first").unwrap();
    crate::estop::engage(root.path(), None, now).unwrap();
    runner.finish_success("first", "done").unwrap();
    assert_eq!(svc.wakeup_events()[0].state, DelegateState::Completed);
    assert!(matches!(start("second"), Err(ServiceError::Unavailable("estop_active"))));
    assert!(matches!(svc.get_delegate("second"), Err(ServiceError::NotFound(_))));
    crate::estop::clear(root.path()).unwrap();
    start("second").unwrap();
    runner.finish_success("second", "done").unwrap();
    assert_eq!(svc.wakeup_events().len(), 2);
}
