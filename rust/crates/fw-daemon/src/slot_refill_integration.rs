#[test]
fn slot_refill_runs_through_local_placement() {
    let skill = crate::storage::tests::temp_root("refill-e2e");
    let dir = skill.join("daemon");
    std::fs::create_dir(&dir).unwrap();
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let stub = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
    let mut svc = SessionService::new(store, stub.clone());
    let wt = std::sync::Arc::new(crate::runner::tests::FakeWorktrees::default());
    svc.set_worktree_provisioner(Some(wt.clone()));
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let thread = br#"{"id":"thr_auto","title":"Routing","provider":"codex","model":"gpt-6.2-sol"}"#;
    assert_eq!(
        send_session(Some(&svc), &post("/v1/threads", &hdr, thread)).status,
        201
    );
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_auto_policy(AutoPolicyStore::new(&dir));
    std::fs::write(
        skill.join("active-queue.md"),
        "- Adjust the palette\n- Fix the layout",
    )
    .unwrap();
    let snap = Snapshot {
        status: &dispatch_status(15., 20., 10.),
        providers: &json!({}),
    };
    let tick = || {
        server.refill_at(&dir, &svc, &snap, at(NOW), || {
            crate::auto_router::AutoDelegateResources {
                ram_pct: Some(25.),
                disk_free_gb: Some(1000.),
                open_prs_in_repo: Some(0),
            }
        })
    };
    tick();
    assert_eq!(svc.active_delegate_count(), Some(0));
    std::fs::write(
        skill.join("config.json"),
        r#"{"slot_refill":{"enabled":true,"auto_dispatch":true,"parent_thread_id":"thr_auto"}}"#,
    )
    .unwrap();
    tick();
    let receipt = slot_refill_producer::projection(Some(&dir));
    assert_eq!(receipt["last_decision"], "dispatched", "{receipt}");
    tick();
    assert_eq!(svc.active_delegate_count(), Some(1));
    assert_eq!(wt.provisioned.lock().unwrap().len(), 1);
    stub.finish_success(receipt["task_id"].as_str().unwrap(), "Done")
        .unwrap();
    std::fs::remove_dir_all(skill).unwrap();
}
