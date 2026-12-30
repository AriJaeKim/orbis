use super::*;

fn peer_sync_status(node: &WorkloadBalancer, peer_id: &str) -> Value {
    let mut peers = node.views();
    let _ = node.config_sync_view(&mut peers);
    peers
        .into_iter()
        .find(|p| p["node_id"] == peer_id)
        .unwrap_or_else(|| panic!("missing peer {peer_id}"))["sync_status"]
        .clone()
}

fn spawn_sync_and_wait(node: &Arc<WorkloadBalancer>) -> std::thread::JoinHandle<()> {
    let entered = node.config_sync.arm_cycle_entered();
    let cloned = node.clone();
    let handle = std::thread::spawn(move || cloned.sync_config());
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("sync_config did not capture before_epoch within 5s");
    handle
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

    let cycle = spawn_sync_and_wait(backup);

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
    assert_eq!(peer_sync_status(backup, MAIN), json!("in_sync"));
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

    let cycle = spawn_sync_and_wait(backup);

    // Re-deliver the exact same revision while sync_config is blocked on Main.
    backup.receive_config(MAIN, current.clone()).unwrap();
    std::fs::write(main.config_sync.root.join(FILE), b"{damaged").unwrap();
    drop(held);
    cycle.join().unwrap();

    let view = status(backup);
    assert_eq!(view["status"], "in_sync", "{view}");
    assert_eq!(view["fallback_active"], false, "{view}");
    assert_eq!(view["error"], Value::Null, "{view}");
    assert_eq!(peer_sync_status(backup, MAIN), json!("in_sync"));
}

#[test]
fn stale_sync_cycle_never_clobbers_role_change_or_forgotten_peer() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let backup = &c[BACKUP];
    backup.sync_config();
    let main_lock_path = main.config_sync.root.join(FILE).with_extension("json.lock");
    let held = storage::store_lock(&main_lock_path).unwrap();

    let cycle = spawn_sync_and_wait(backup);

    // Promote Backup to Main while its old follower cycle is still in flight.
    backup.set_sync_role(None, Main).unwrap();
    std::fs::write(main.config_sync.root.join(FILE), b"{damaged").unwrap();
    drop(held);
    cycle.join().unwrap();

    let view = status(backup);
    assert_eq!(view["local_role"], "main", "{view}");
    assert_eq!(view["fallback_active"], false, "{view}");
    assert_eq!(view["error"], Value::Null, "{view}");
    assert_eq!(peer_sync_status(backup, MAIN), json!("unknown"));
    assert!(!locked(&backup.config_sync.live).peers.contains_key(MAIN));

    // Also verify forget_sync_peer invalidates an in-flight follower cycle and
    // clears stale fallback/error state without letting the stale cycle re-add the peer.
    let c2 = Cluster::new();
    let m2 = &c2[MAIN];
    let w2 = &c2[WORKER];
    w2.sync_config();
    let stale_epoch = {
        let mut live = locked(&w2.config_sync.live);
        live.fallback = true;
        live.error = Some("main_offline");
        live.peer_etags.insert(MAIN.into(), ("\"etag\"".into(), m2.serve_config().unwrap()));
        live.epoch
    };
    let lock2 = m2.config_sync.root.join(FILE).with_extension("json.lock");
    let held2 = storage::store_lock(&lock2).unwrap();
    let cycle2 = spawn_sync_and_wait(w2);

    w2.forget_sync_peer(MAIN).unwrap();
    // Direct stale-epoch mutations must be rejected too.
    w2.config_sync.see(stale_epoch, MAIN, Some(Main), "refused");
    assert!(w2.config_sync.prepare_conditional_cache(stale_epoch, MAIN, false).is_none());
    std::fs::write(m2.config_sync.root.join(FILE), b"{damaged").unwrap();
    drop(held2);
    cycle2.join().unwrap();

    let view2 = status(w2);
    assert_eq!(view2["status"], "unconfigured", "{view2}");
    assert_eq!(view2["fallback_active"], false, "{view2}");
    assert_eq!(view2["error"], Value::Null, "{view2}");
    assert_eq!(peer_sync_status(w2, MAIN), json!("unknown"));
    assert!(!locked(&w2.config_sync.live).peers.contains_key(MAIN));
    assert!(!locked(&w2.config_sync.live).peer_etags.contains_key(MAIN));
}

#[test]
fn stale_epoch_cannot_clobber_peer_etags_or_sync_status() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let backup = &c[BACKUP];
    backup.sync_config();
    let wire = main.serve_config().unwrap();
    let stale_epoch = {
        let mut live = locked(&backup.config_sync.live);
        live.peer_etags.insert(MAIN.into(), ("\"v1\"".into(), wire.clone()));
        live.epoch
    };
    // Simulate a role/push epoch bump with a newer ETag.
    backup.receive_config(MAIN, snapshot(main)).unwrap();
    {
        let mut live = locked(&backup.config_sync.live);
        live.peer_etags.insert(MAIN.into(), ("\"v2\"".into(), wire));
    }

    backup.config_sync.see(stale_epoch, MAIN, None, "refused");
    assert!(
        backup
            .config_sync
            .prepare_conditional_cache(stale_epoch, MAIN, true)
            .is_none()
    );
    assert_eq!(peer_sync_status(backup, MAIN), json!("in_sync"));
    assert_eq!(
        locked(&backup.config_sync.live).peer_etags.get(MAIN).map(|(t, _)| t.as_str()),
        Some("\"v2\"")
    );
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
