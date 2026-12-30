use super::*;

fn wait_until_sync_holds_run_lock(node: &WorkloadBalancer) {
    let start = Instant::now();
    while node.config_sync.run.try_lock().is_ok() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "sync_config did not enter cycle within 5s"
        );
        std::thread::yield_now();
    }
    // Let sync_config advance past capturing `before_epoch` into the blocked remote read.
    std::thread::sleep(Duration::from_millis(20));
}

#[test]
fn stale_sync_cycle_never_clobbers_newer_receive_config() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let backup = &c[BACKUP];
    backup.sync_config();

    set_model(main, "org-v2");
    let next = main.config_sync.publish(None).unwrap().unwrap().snapshot.unwrap();
    let main_lock_path = main.config_sync.root.join(FILE).with_extension("json.lock");
    let held = storage::store_lock(&main_lock_path).unwrap();

    let b = backup.clone();
    let cycle = std::thread::spawn(move || b.sync_config());
    wait_until_sync_holds_run_lock(backup);

    // While backup's pull from Main is blocked, Main pushes the newer snapshot directly.
    backup.receive_config(MAIN, next.clone()).unwrap();
    // Corrupt Main's store before releasing the lock so the in-flight pull finishes with Err("main_refused").
    std::fs::write(main.config_sync.root.join(FILE), b"{damaged").unwrap();
    drop(held);
    cycle.join().unwrap();

    let view = status(backup);
    assert_eq!(view["status"], "in_sync", "{view}");
    assert_eq!(view["fallback_active"], false, "{view}");
    assert_eq!(view["error"], Value::Null, "{view}");
    assert_eq!(snapshot(backup), next);
    let served = json!(backup.serve_config().unwrap());
    assert_eq!(served["authority_source"], "main");
}

#[test]
fn stale_sync_cycle_never_clobbers_same_revision_receive_config() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let backup = &c[BACKUP];
    backup.sync_config();
    let current = snapshot(backup);
    let main_lock_path = main.config_sync.root.join(FILE).with_extension("json.lock");
    let held = storage::store_lock(&main_lock_path).unwrap();

    let b = backup.clone();
    let cycle = std::thread::spawn(move || b.sync_config());
    wait_until_sync_holds_run_lock(backup);

    // Re-deliver the exact same revision while sync_config is blocked on Main.
    backup.receive_config(MAIN, current.clone()).unwrap();
    std::fs::write(main.config_sync.root.join(FILE), b"{damaged").unwrap();
    drop(held);
    cycle.join().unwrap();

    let view = status(backup);
    assert_eq!(view["status"], "in_sync", "{view}");
    assert_eq!(view["fallback_active"], false, "{view}");
    assert_eq!(view["error"], Value::Null, "{view}");
}

#[test]
fn stale_sync_cycle_never_clobbers_role_change_or_forgotten_peer() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let backup = &c[BACKUP];
    backup.sync_config();
    let main_lock_path = main.config_sync.root.join(FILE).with_extension("json.lock");
    let held = storage::store_lock(&main_lock_path).unwrap();

    let b = backup.clone();
    let cycle = std::thread::spawn(move || b.sync_config());
    wait_until_sync_holds_run_lock(backup);

    // Promote Backup to Main while its old follower cycle is still in flight.
    backup.set_sync_role(None, Main).unwrap();
    std::fs::write(main.config_sync.root.join(FILE), b"{damaged").unwrap();
    drop(held);
    cycle.join().unwrap();

    let view = status(backup);
    assert_eq!(view["local_role"], "main", "{view}");
    assert_eq!(view["fallback_active"], false, "{view}");
    assert_eq!(view["error"], Value::Null, "{view}");

    // Also verify forget_sync_peer invalidates an in-flight follower cycle.
    let c2 = Cluster::new();
    let m2 = &c2[MAIN];
    let w2 = &c2[WORKER];
    w2.sync_config();
    let lock2 = m2.config_sync.root.join(FILE).with_extension("json.lock");
    let held2 = storage::store_lock(&lock2).unwrap();
    let w = w2.clone();
    let cycle2 = std::thread::spawn(move || w.sync_config());
    wait_until_sync_holds_run_lock(w2);

    w2.forget_sync_peer(MAIN).unwrap();
    std::fs::write(m2.config_sync.root.join(FILE), b"{damaged").unwrap();
    drop(held2);
    cycle2.join().unwrap();

    let view2 = status(w2);
    assert_eq!(view2["fallback_active"], false, "{view2}");
    assert_eq!(view2["error"], Value::Null, "{view2}");
}

#[test]
fn repeated_sync_cycles_keep_valid_backup_fallback_until_main_returns() {
    let c = Cluster::new();
    c[BACKUP].sync_config();
    let initial = snapshot(&c[BACKUP]);
    c.online(&[BACKUP, WORKER]);

    for _ in 0..3 {
        c[BACKUP].sync_config();
        let view = status(&c[BACKUP]);
        assert_eq!(view["status"], "fallback_active", "{view}");
        assert_eq!(view["fallback_active"], true, "{view}");
        assert_eq!(view["error"], Value::Null, "{view}");
        assert_eq!(snapshot(&c[BACKUP]), initial);
    }

    c.online(&[MAIN, BACKUP, WORKER]);
    set_model(&c[MAIN], "org-after-return");
    c[BACKUP].sync_config();
    let view = status(&c[BACKUP]);
    assert_eq!(view["status"], "in_sync", "{view}");
    assert_eq!(view["fallback_active"], false, "{view}");
    assert_eq!(view["error"], Value::Null, "{view}");
    assert!(has_model(&c[BACKUP], "org-after-return"));
}
