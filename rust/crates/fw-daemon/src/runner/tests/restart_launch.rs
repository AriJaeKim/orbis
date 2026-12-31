use super::*;
use std::sync::Barrier;

struct PausedRunner {
    barrier: Barrier,
    stub: StubAgentRunner,
}

impl AgentRunner for PausedRunner {
    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        assert_eq!(request.permission_mode, PermissionMode::FullAccess);
        self.barrier.wait();
        self.barrier.wait();
        self.stub.start(request, plan, sink)
    }

    fn cancel(&self, id: &str) -> Result<CancelOutcome, RunnerError> {
        self.stub.cancel(id)
    }
}

fn interrupted_launch(change: &str, expected: DelegateState) {
    let root = temp_root(change);
    let runner = Arc::new(PausedRunner {
        barrier: Barrier::new(2),
        stub: StubAgentRunner::new(),
    });
    let mut svc = SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone());
    svc.managed_policy_path = root.join("policy.json");
    parent_thread(&svc, "parent");
    let set_ceiling = |mode: PermissionMode| {
        fs::write(
            root.join("sessions/permission-ceilings/parent.json"),
            serde_json::json!({"schema_version": 1, "permission_ceiling": mode}).to_string(),
        )
        .unwrap();
    };
    set_ceiling(PermissionMode::FullAccess);
    let mut request = delegate_request("child", "parent");
    request.permission_mode = Some(PermissionMode::FullAccess);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| svc.create_delegate(request, Utc::now()));
        runner.barrier.wait();
        let reopened = ThreadStore::open(&root).unwrap();
        assert_eq!(
            reopened.get_delegate("child").unwrap().state,
            DelegateState::Starting
        );
        match change {
            "restart" => reopened.reconcile_interrupted_runs(Utc::now()).unwrap(),
            "cancel" => {
                assert_eq!(svc.cancel_delegate("child", None, Utc::now()).unwrap().state, expected);
            }
            "ceiling" => set_ceiling(PermissionMode::ReadOnly),
            "policy" => fs::write(
                &svc.managed_policy_path,
                r#"{"schema_version":1,"organization":"Org","limits":{"denied_providers":["codex"]}}"#,
            ).unwrap(),
            _ => unreachable!(),
        }
        runner.barrier.wait();
        assert!(worker.join().unwrap().is_err());
    });
    assert!(runner.stub.recorded_runs().is_empty());
    let store = ThreadStore::open(&root).unwrap();
    store.reconcile_interrupted_runs(Utc::now()).unwrap();
    assert_eq!(store.get_delegate("child").unwrap().state, expected);
}

#[test]
fn primary_recovery_prevents_late_launch() {
    interrupted_launch("restart", DelegateState::Failed);
}

#[test]
fn cancellation_before_registration_prevents_late_launch() {
    interrupted_launch("cancel", DelegateState::Cancelled);
}

#[test]
fn lowered_parent_ceiling_prevents_late_launch() {
    interrupted_launch("ceiling", DelegateState::Failed);
}

#[test]
fn revoked_provider_prevents_late_launch() {
    interrupted_launch("policy", DelegateState::Failed);
}

#[test]
fn cancelled_delivery_keeps_launch_fenced_until_persistence() {
    let root = temp_root("cancel-delivery");
    let store = ThreadStore::open(&root).unwrap();
    let svc = SessionService::new(store, Arc::new(StubAgentRunner::new()));
    parent_thread(&svc, "thr_001");
    let req = sample_request(AgentProvider::Codex, "test");
    svc.thread_store().lock().unwrap().create_delegate(crate::threads::NewDelegate {
        id: Some(req.run_id.clone()), parent_thread_id: req.parent_thread_id.clone(),
        provider: "codex".into(), model: req.model.clone(), worktree: None,
    }, Utc::now()).unwrap();
    svc.mark_cancelling(&req.run_id);
    let sink = svc.coordinated_sink();
    // Reject delivery before the terminal write and simulate the paused starter.
    sink.emit(CompletionEvent {
        run_id: req.run_id.clone(), parent_thread_id: "wrong".into(),
        state: DelegateState::Cancelled, provider: "codex".into(),
        model: req.model.clone(), summary: None, emitted_at: Utc::now().to_rfc3339(),
        survivors: None,
    });
    assert_eq!(svc.get_delegate(&req.run_id).unwrap().state, DelegateState::Starting);
    assert!(sink.launch_guard(&req).is_err());
    let run = svc.cancel_delegate(&req.run_id, Some("stop".into()), Utc::now()).unwrap();
    assert_eq!(run.state, DelegateState::Cancelled);
    assert_eq!(run.summary.as_deref(), Some("stop"));
    assert_eq!(svc.wakeup_events().len(), 1);
}

#[test]
fn peer_cancel_records_intent_under_live_lease_then_recovers_orphan() {
    let root = temp_root("peer-cancel");
    let store = ThreadStore::open(&root).unwrap();
    let peer = SessionService::new(ThreadStore::open(&root).unwrap(), Arc::new(StubAgentRunner::new()));
    parent_thread(&peer, "parent");
    store.create_delegate(crate::threads::NewDelegate {
        id: Some("child".into()), parent_thread_id: "parent".into(),
        provider: "codex".into(), model: "test".into(), worktree: None,
    }, Utc::now()).unwrap();
    let lease = crate::storage::lock(&store.delegate_live_path("child").unwrap()).unwrap().unwrap();
    for state in [DelegateState::Starting, DelegateState::Working] {
        if state == DelegateState::Working {
            store.transition_delegate("child", state, None, Utc::now()).unwrap();
        }
        // The lease owner alone may signal the child. The peer only records the request.
        assert_eq!(peer.cancel_delegate("child", None, Utc::now()).unwrap().state, state);
        assert_eq!(store.get_delegate("child").unwrap().state, state);
        assert!(store.delegate_cancel_intent("child").unwrap().is_some());
        assert!(peer.wakeup_events().is_empty());
    }
    drop(lease);
    assert_eq!(peer.cancel_delegate("child", None, Utc::now()).unwrap().state, DelegateState::Cancelled);
    assert_eq!(peer.wakeup_events().len(), 1);
}
