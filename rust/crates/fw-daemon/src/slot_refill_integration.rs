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
    let tick = |repo: bool| {
        server.refill_at(
            &dir,
            &svc,
            &snap,
            at(NOW),
            || repo.then_some(skill.as_path()),
            || crate::auto_router::AutoDelegateResources {
                ram_pct: Some(25.),
                disk_free_gb: Some(1000.),
                open_prs_in_repo: Some(0),
            },
        )
    };
    tick(true);
    assert_eq!(svc.active_delegate_count(), Some(0));
    std::fs::write(
        skill.join("config.json"),
        r#"{"slot_refill":{"enabled":true,"auto_dispatch":true,"parent_thread_id":"thr_auto"}}"#,
    )
    .unwrap();
    tick(false);
    let held = slot_refill_producer::projection(Some(&dir));
    assert_eq!(held["blocked_reason"], "repo_unresolved");
    assert_eq!(held["available_slots"], 0);
    let hook: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("slot_refill.json")).unwrap()).unwrap();
    assert_eq!(hook["snapshot"]["provider_gates"]["auto"], "hold");
    let config = std::fs::read_to_string(skill.join("config.json")).unwrap();
    for (field, value) in [
        ("max_heavy_local", 0),
        ("target_slots_per_pool", 0),
        ("max_ram_pct", 10),
    ] {
        let mut cfg: serde_json::Value = serde_json::from_str(&config).unwrap();
        cfg["slot_refill"][field] = json!(value);
        std::fs::write(skill.join("config.json"), cfg.to_string()).unwrap();
        tick(true);
        assert_eq!(
            slot_refill_producer::projection(Some(&dir))["blocked_reason"],
            "refill_policy"
        );
    }
    std::fs::write(skill.join("config.json"), config).unwrap();
    let status = dir.join("slot_refill_status.json");
    for bad in [
        "{",
        "{}",
        r#"{"retry_at":0}"#,
        r#"{"schema_version":1,"retry_at":0}"#,
        r#"{"retry_at":"bad"}"#,
    ] {
        std::fs::write(&status, bad).unwrap();
        tick(true);
        assert_eq!(
            slot_refill_producer::projection(Some(&dir))["blocked_reason"],
            "receipt_corrupt"
        );
        assert_eq!(std::fs::read_to_string(&status).unwrap(), bad);
    }
    std::fs::remove_file(&status).unwrap();
    let lock = svc.refill_tick.lock().unwrap();
    tick(true);
    assert_eq!(svc.active_delegate_count(), Some(0));
    drop(lock);
    tick(true);
    let receipt = slot_refill_producer::projection(Some(&dir));
    assert_eq!(receipt["last_decision"], "dispatched", "{receipt}");
    tick(true);
    assert_eq!(svc.active_delegate_count(), Some(1));
    assert_eq!(
        slot_refill_producer::projection(Some(&dir))["available_slots"],
        0
    );
    assert_eq!(
        wt.provisioned.lock().unwrap()[0].3.as_deref(),
        skill.to_str()
    );
    assert_eq!(wt.provisioned.lock().unwrap().len(), 1);
    stub.finish_success(receipt["task_id"].as_str().unwrap(), "Done")
        .unwrap();
    std::fs::remove_dir_all(skill).unwrap();
}
