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
