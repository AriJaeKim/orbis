use super::*;

/// Fails the cancel unless the request is already on disk when the signal arrives.
struct IntentCheckingRunner {
    root: PathBuf,
    stub: StubAgentRunner,
    seen: Mutex<Vec<Option<String>>>,
}

impl AgentRunner for IntentCheckingRunner {
    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        self.stub.start(request, plan, sink)
    }

    fn cancel(&self, id: &str) -> Result<CancelOutcome, RunnerError> {
        let intent = ThreadStore::open(&self.root).unwrap().delegate_cancel_intent(id).unwrap();
        self.seen.lock().unwrap().push(intent.map(|intent| intent.reason));
        self.stub.cancel(id)
    }
}

#[test]
fn intent_is_on_disk_before_the_runner_is_signalled() {
    let root = temp_root("cancel-intent-order");
    let runner = Arc::new(IntentCheckingRunner {
        root: root.clone(),
        stub: StubAgentRunner::new(),
        seen: Mutex::new(Vec::new()),
    });
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), runner.clone());
    parent_thread(&svc, "parent");
    svc.create_delegate(delegate_request("child", "parent"), Utc::now()).unwrap();
    let run = svc.cancel_delegate("child", Some("stop".into()), Utc::now()).unwrap();
    assert_eq!(run.state, DelegateState::Cancelled);
    assert_eq!(*runner.seen.lock().unwrap(), vec![Some("stop".to_owned())]);
    assert_eq!(svc.delegate_cancel_intent("child").unwrap().reason, "stop");
    assert_eq!(svc.wakeup_events().len(), 1);
    // Repeating the cancel neither signals again nor emits again.
    assert_eq!(svc.cancel_delegate("child", None, Utc::now()).unwrap().state, DelegateState::Cancelled);
    assert_eq!(runner.seen.lock().unwrap().len(), 1);
    assert_eq!(svc.wakeup_events().len(), 1);
}

#[test]
fn peer_records_intent_and_the_owner_honors_it_on_its_next_pass() {
    let root = temp_root("cancel-intent-peer");
    let owner_runner = Arc::new(StubAgentRunner::new());
    let owner = SessionService::new(ThreadStore::open(&root).unwrap(), owner_runner.clone());
    let peer = SessionService::new(ThreadStore::open(&root).unwrap(), Arc::new(StubAgentRunner::new()));
    parent_thread(&owner, "parent");
    owner.create_delegate(delegate_request("child", "parent"), Utc::now()).unwrap();
    // Stand in for the owner's process lease on its running child.
    let store = ThreadStore::open(&root).unwrap();
    let lease = crate::storage::lock(&store.delegate_live_path("child").unwrap()).unwrap().unwrap();

    let seen = peer.cancel_delegate("child", Some("peer stop".into()), Utc::now()).unwrap();
    assert!(!seen.state.is_terminal());
    assert_eq!(store.delegate_cancel_intent("child").unwrap().unwrap().reason, "peer stop");
    assert!(peer.wakeup_events().is_empty());
    // The peer's own pass must not touch a child another daemon leases.
    assert_eq!(peer.honor_cancel_intents(Utc::now()), 0);
    assert!(!store.get_delegate("child").unwrap().state.is_terminal());

    assert_eq!(owner.honor_cancel_intents(Utc::now()), 1);
    let done = store.get_delegate("child").unwrap();
    assert_eq!(done.state, DelegateState::Cancelled);
    assert_eq!(done.summary.as_deref(), Some("peer stop"));
    assert_eq!(owner.wakeup_events().len(), 1);
    assert_eq!(owner.honor_cancel_intents(Utc::now()), 0);
    drop(lease);
}

/// Make `path` fail to read with an I/O error until the guard is dropped.
#[cfg(windows)]
fn hold_unreadable(path: &std::path::Path) -> Box<dyn std::any::Any> {
    use std::os::windows::fs::OpenOptionsExt;
    // No sharing: every other open fails the way an antivirus scan makes it fail.
    Box::new(std::fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap())
}

#[cfg(unix)]
fn hold_unreadable(path: &std::path::Path) -> Box<dyn std::any::Any> {
    use std::os::unix::fs::PermissionsExt;
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    Box::new(Restore(path.to_path_buf()))
}

#[test]
fn transiently_unreadable_file_is_retried_and_honored_once_readable() {
    let root = temp_root("cancel-intent-unreadable");
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), Arc::new(StubAgentRunner::new()));
    parent_thread(&svc, "parent");
    svc.create_delegate(delegate_request("locked", "parent"), Utc::now()).unwrap();
    let store = ThreadStore::open(&root).unwrap();
    store.request_delegate_cancel("locked", "peer stop", Utc::now()).unwrap();
    let path = root.join("sessions/delegates/locked.json");
    // Age the file past the scan overlap: only the retry set can bring it back.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(old).unwrap();

    let held = hold_unreadable(&path);
    let since = Some(std::time::SystemTime::now());
    let (found, unreadable) = store.pending_cancel_intents(None, &Default::default()).unwrap();
    // Root can read a mode-000 file, so the rest proves nothing there.
    if !found.is_empty() {
        return;
    }
    assert_eq!(unreadable.iter().map(String::as_str).collect::<Vec<_>>(), ["locked"]);
    assert_eq!(svc.honor_cancel_intents(Utc::now()), 0);
    drop(held);

    // Control: without the retry set the aged file is not read again.
    assert!(store.pending_cancel_intents(since, &Default::default()).unwrap().0.is_empty());
    assert_eq!(svc.honor_cancel_intents(Utc::now()), 1);
    assert_eq!(svc.get_delegate("locked").unwrap().state, DelegateState::Cancelled);
    assert_eq!(svc.honor_cancel_intents(Utc::now()), 0);
}

#[test]
fn recorded_intent_blocks_a_later_launch() {
    let root = temp_root("cancel-intent-launch");
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), Arc::new(StubAgentRunner::new()));
    parent_thread(&svc, "thr_001");
    let req = sample_request(AgentProvider::Codex, "test");
    let store = ThreadStore::open(&root).unwrap();
    store.create_delegate(crate::threads::NewDelegate {
        id: Some(req.run_id.clone()), parent_thread_id: req.parent_thread_id.clone(),
        provider: "codex".into(), model: req.model.clone(), worktree: None,
    }, Utc::now()).unwrap();
    // Written by another daemon: this service holds no in-memory cancel state.
    store.request_delegate_cancel(&req.run_id, "peer stop", Utc::now()).unwrap();
    let sink = svc.coordinated_sink();
    assert!(sink.launch_guard(&req).is_err() && sink.relaunch_guard(&req.run_id, &req).is_err());
    assert_eq!(svc.honor_cancel_intents(Utc::now()), 1);
    assert_eq!(svc.get_delegate(&req.run_id).unwrap().state, DelegateState::Cancelled);
}

#[test]
fn corrupt_sibling_does_not_block_another_runs_cancel_and_later_requests_are_found() {
    let root = temp_root("cancel-intent-corrupt");
    let svc = SessionService::new(ThreadStore::open(&root).unwrap(), Arc::new(StubAgentRunner::new()));
    parent_thread(&svc, "parent");
    for id in ["broken", "first", "second"] {
        svc.create_delegate(delegate_request(id, "parent"), Utc::now()).unwrap();
    }
    std::fs::write(root.join("sessions/delegates/broken.json"), b"{not json").unwrap();
    // Another daemon records both requests: this service holds no in-memory state for them.
    let peer = ThreadStore::open(&root).unwrap();
    peer.request_delegate_cancel("first", "peer stop", Utc::now()).unwrap();
    assert_eq!(svc.honor_cancel_intents(Utc::now()), 1);
    assert_eq!(svc.get_delegate("first").unwrap().state, DelegateState::Cancelled);
    assert!(!svc.get_delegate("second").unwrap().state.is_terminal());
    // A request written after the first full pass is picked up by the next one.
    peer.request_delegate_cancel("second", "peer stop", Utc::now()).unwrap();
    assert_eq!(svc.honor_cancel_intents(Utc::now()), 1);
    assert_eq!(svc.get_delegate("second").unwrap().state, DelegateState::Cancelled);
    assert_eq!(svc.honor_cancel_intents(Utc::now()), 0);
}
