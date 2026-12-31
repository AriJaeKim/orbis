use super::*;
use crate::storage::tests::temp_root;
use PeerRole::{Backup, Main, Worker};

mod balancing;
mod transfers;

const MAIN: &str = "main.example.org";
const BACKUP: &str = "backup.example.org";
const WORKER: &str = "worker.example.org";

struct Cluster(BTreeMap<&'static str, Arc<WorkloadBalancer>>);

impl Cluster {
    /// Three linked computers that have all chosen the same Main and Backup.
    fn new() -> Self {
        let names = [MAIN, BACKUP, WORKER];
        let cluster = Self(names.map(|name| (name, machine())).into());
        for name in names {
            let node = &cluster[name];
            for (peer, ip) in names.into_iter().zip(["10.0.0.1", "10.0.0.2", "10.0.0.3"]) {
                if peer != name {
                    node.simulated_named_link(peer, ip);
                }
            }
            for (peer, role) in [(MAIN, Main), (BACKUP, Backup)] {
                let target = (peer != name).then_some(peer);
                node.set_sync_role(target, role).unwrap();
            }
        }
        cluster.online(&names);
        cluster
    }

    fn online(&self, up: &[&str]) {
        for (name, node) in &self.0 {
            let reachable = self
                .0
                .iter()
                .filter(|(peer, _)| *peer != name && up.contains(peer) && up.contains(name))
                .map(|(peer, b)| ((*peer).to_owned(), (b.clone(), (*name).to_owned())))
                .collect();
            *locked(&node.config_sync.remote) = Some(reachable);
        }
    }
}

impl std::ops::Index<&str> for Cluster {
    type Output = Arc<WorkloadBalancer>;
    fn index(&self, name: &str) -> &Self::Output {
        &self.0[name]
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        // Break the reference cycle between the simulated computers.
        for node in self.0.values() {
            *locked(&node.config_sync.remote) = None;
        }
    }
}

fn machine() -> Arc<WorkloadBalancer> {
    let dir = temp_root("config-sync").join("daemon");
    std::fs::create_dir_all(&dir).unwrap();
    Arc::new(WorkloadBalancer::new(dir))
}

fn set_model(node: &WorkloadBalancer, model: &str) {
    let patch = serde_json::from_value(json!({"burn_mode_models": {model: true}})).unwrap();
    node.config_sync.toggles().apply_patch(&patch, 1).unwrap();
}

fn has_model(node: &WorkloadBalancer, model: &str) -> bool {
    let toggles = node.config_sync.toggles().load().unwrap();
    toggles.burn_mode_models.contains_key(model)
}

fn snapshot(node: &WorkloadBalancer) -> Snapshot {
    node.config_sync.read().unwrap().unwrap().snapshot.unwrap()
}

fn status(node: &WorkloadBalancer) -> Value {
    node.config_sync_view(&mut [])
}

fn rewrite(node: &WorkloadBalancer, edit: impl FnOnce(&mut State)) {
    node.config_sync
        .change(false, |state| {
            edit(state);
            Ok(())
        })
        .unwrap();
}

#[test]
fn config_sync_defaults_to_worker_without_creating_a_store() {
    let node = machine();
    node.simulated_named_link(MAIN, "10.0.0.1");
    let mut peers = node.views();
    let view = node.config_sync_view(&mut peers);
    assert_eq!(view["local_role"], "worker");
    assert_eq!(view["status"], "unconfigured");
    assert_eq!(view["fallback_active"], false);
    assert_eq!((&peers[0]["role"], &peers[0]["sync_status"]), (&json!("worker"), &json!("unknown")));
    node.sync_config();
    node.serve_config().unwrap();
    assert!(!node.config_sync.root.join(FILE).exists());
}

#[test]
fn config_sync_peer_roles_persist_with_one_main_and_one_backup() {
    let node = machine();
    node.simulated_named_link(MAIN, "10.0.0.1");
    node.simulated_named_link(BACKUP, "10.0.0.2");
    assert_eq!(node.set_sync_role(Some("other.example.org"), Main), Err("unknown_peer"));
    node.set_sync_role(None, Main).unwrap();
    node.set_sync_role(Some(BACKUP), Backup).unwrap();
    node.set_sync_role(Some(MAIN), Main).unwrap();
    let reopened = WorkloadBalancer::new(node.config_sync.root.clone());
    let state = reopened.config_sync.read().unwrap().unwrap();
    assert_eq!(state.role, Worker);
    assert_eq!(state.peers, [(BACKUP.into(), Backup), (MAIN.into(), Main)].into());
    node.set_sync_role(Some(BACKUP), Main).unwrap();
    let state = node.config_sync.read().unwrap().unwrap();
    assert_eq!(state.peers, [(BACKUP.into(), Main)].into());
    node.forget_sync_peer(BACKUP).unwrap();
    assert!(node.config_sync.read().unwrap().unwrap().peers.is_empty());
}

#[test]
fn config_sync_main_updates_backup_and_worker() {
    let c = Cluster::new();
    assert_eq!(snapshot(&c[MAIN]).config_revision, 1);
    set_model(&c[MAIN], "org-model");
    c[MAIN].sync_config();
    let ours = snapshot(&c[MAIN]);
    assert_eq!(ours.config_revision, 2);
    for name in [BACKUP, WORKER] {
        assert!(has_model(&c[name], "org-model"));
        assert_eq!(snapshot(&c[name]), ours);
        let view = status(&c[name]);
        assert_eq!(view["status"], "in_sync");
        assert_eq!(view["active_authority"], MAIN);
        assert_eq!(view["config_sha256"], ours.sha256);
    }
    let mut peers = c[MAIN].views();
    let view = c[MAIN].config_sync_view(&mut peers);
    assert_eq!((&view["local_role"], &view["status"]), (&json!("main"), &json!("in_sync")));
    assert!(peers.iter().all(|p| p["sync_status"] == "in_sync"), "{peers:?}");
    // Unchanged settings keep their revision.
    c[MAIN].sync_config();
    assert_eq!(snapshot(&c[MAIN]), ours);
}

#[test]
fn rejected_config_push_skips_unchanged_payload_until_retry_or_change() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let worker = &c[WORKER];
    let sync = &main.config_sync;
    worker.set_sync_role(Some(MAIN), Worker).unwrap();
    main.sync_config();
    let first = locked(&sync.live).rejected_pushes[WORKER].retry_at;
    assert_eq!(snapshot(&c[BACKUP]), snapshot(main));

    // Choosing Main is private. The GET still looks identical, but a repeated
    // POST would now succeed and install the snapshot.
    worker.set_sync_role(Some(MAIN), Main).unwrap();
    main.sync_config();
    assert!(worker.serve_config().unwrap().snapshot.is_none());
    assert_eq!(locked(&sync.live).peers[WORKER].status, "refused");
    assert_eq!(locked(&sync.live).rejected_pushes[WORKER].retry_at, first);

    locked(&sync.live).rejected_pushes.get_mut(WORKER).unwrap().retry_at = Instant::now();
    main.sync_config();
    assert_eq!(snapshot(worker), snapshot(main));
    assert!(!locked(&sync.live).rejected_pushes.contains_key(WORKER));

    worker.set_sync_role(Some(MAIN), Worker).unwrap();
    set_model(main, "org-rejected");
    main.sync_config();
    assert!(!has_model(worker, "org-rejected"));
    worker.set_sync_role(Some(MAIN), Main).unwrap();
    set_model(main, "org-changed");
    main.sync_config();
    assert!(has_model(worker, "org-changed"));
    assert!(!locked(&sync.live).rejected_pushes.contains_key(WORKER));
}

#[test]
fn rejected_large_config_uses_digest_and_observes_remote_changes() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let sync = &main.config_sync;
    let peer = &main.sync_links().unwrap()[WORKER];
    let wire = c[WORKER].serve_config().unwrap();
    let large = Snapshot::seal(
        json!({"unsupported": "x".repeat(64 * 1024)}),
        2,
        1,
        &snapshot(main).source_node_id,
    ).unwrap();
    let epoch = locked(&sync.live).epoch;
    assert_eq!(sync.push_if_needed(epoch, peer, &large, &wire), "refused");
    // A real second send would now return offline.
    sync.simulate_offline();
    assert_eq!(sync.push_if_needed(epoch, peer, &large, &wire), "refused");
    assert_eq!(sync.push_if_needed(epoch, peer, &snapshot(main), &wire), "offline");
    c.online(&[MAIN, WORKER]);
    assert_eq!(sync.push_if_needed(epoch, peer, &large, &wire), "refused");
    sync.simulate_offline();
    let changed = Wire { role: Backup, ..wire };
    assert_eq!(sync.push_if_needed(epoch, peer, &large, &changed), "offline");
    assert!(!locked(&sync.live).rejected_pushes.contains_key(WORKER));
}

#[test]
fn config_sync_followers_pull_from_main_and_drop_local_edits() {
    let c = Cluster::new();
    set_model(&c[MAIN], "org-model");
    set_model(&c[WORKER], "org-local-edit");
    c[WORKER].sync_config();
    assert!(has_model(&c[WORKER], "org-model"));
    assert!(!has_model(&c[WORKER], "org-local-edit"));
    // Drift is repaired even when the revision is unchanged.
    set_model(&c[WORKER], "org-local-edit");
    c[WORKER].sync_config();
    assert!(!has_model(&c[WORKER], "org-local-edit"));
}

#[test]
fn config_sync_backup_is_the_fallback_while_main_is_offline() {
    let c = Cluster::new();
    c[WORKER].sync_config();
    set_model(&c[MAIN], "org-model");
    c[BACKUP].sync_config();
    let mirrored = snapshot(&c[BACKUP]);
    c.online(&[BACKUP, WORKER]);
    c[BACKUP].sync_config();
    let view = status(&c[BACKUP]);
    assert_eq!(view["status"], "fallback_active");
    assert_eq!(view["active_authority"], "local");
    let served = c[BACKUP].serve_config().unwrap();
    assert_eq!(json!(served)["authority_source"], "backup_fallback");

    c[WORKER].sync_config();
    assert!(has_model(&c[WORKER], "org-model"));
    assert_eq!(snapshot(&c[WORKER]), mirrored);
    let view = status(&c[WORKER]);
    assert_eq!(view["authority_source"], "backup_fallback");
    assert_eq!(view["active_authority"], BACKUP);
    assert_eq!(view["fallback_active"], true);

    // A local edit on the backup never becomes a new revision.
    set_model(&c[BACKUP], "org-backup-edit");
    c[BACKUP].sync_config();
    assert_eq!(snapshot(&c[BACKUP]), mirrored);

    c.online(&[MAIN, BACKUP, WORKER]);
    set_model(&c[MAIN], "org-newer");
    for name in [MAIN, BACKUP, WORKER] {
        c[name].sync_config();
        assert_eq!(status(&c[name])["status"], "in_sync");
        assert_eq!(status(&c[name])["fallback_active"], false);
        assert_eq!(snapshot(&c[name]), snapshot(&c[MAIN]));
        assert!(has_model(&c[name], "org-newer"));
        assert!(!has_model(&c[name], "org-backup-edit"));
    }
}

#[test]
fn config_sync_worker_alone_reports_stale() {
    let c = Cluster::new();
    c[WORKER].sync_config();
    c.online(&[WORKER]);
    c[WORKER].sync_config();
    let view = status(&c[WORKER]);
    assert_eq!(view["status"], "stale");
    assert_eq!(view["error"], "main_and_backup_offline");
    assert_eq!(view["fallback_active"], false);
}

#[test]
fn config_sync_refusal_from_main_never_starts_fallback() {
    let c = Cluster::new();
    c[BACKUP].sync_config();
    std::fs::write(c[MAIN].config_sync.root.join(FILE), b"{damaged").unwrap();
    for name in [BACKUP, WORKER] {
        c[name].sync_config();
        assert_eq!(status(&c[name])["error"], "main_refused");
        assert_eq!(status(&c[name])["fallback_active"], false);
    }
    let view = status(&c[MAIN]);
    assert_eq!((&view["status"], &view["error"]), (&json!("stale"), &json!(UNAVAILABLE)));
    assert_eq!(c[MAIN].set_sync_role(None, Main), Err(UNAVAILABLE));
}

#[test]
fn config_sync_rejects_stale_tampered_and_private_snapshots_without_changes() {
    let c = Cluster::new();
    let old = snapshot(&c[MAIN]);
    set_model(&c[MAIN], "org-model");
    c[MAIN].sync_config();
    let current = snapshot(&c[BACKUP]);
    let toggles = c[BACKUP].config_sync.toggles().load().unwrap();
    let send = |next: Snapshot| c[BACKUP].receive_config(MAIN, next).map(drop);

    assert_eq!(send(old), Err("stale_config_revision"));
    let mut tampered = current.clone();
    tampered.config_revision += 1;
    assert_eq!(send(tampered), Err("snapshot_hash_mismatch"));
    let mut tampered = current.clone();
    tampered.config["pace_models"]["org-evil"] = json!(true);
    assert_eq!(send(tampered), Err("snapshot_hash_mismatch"));

    let reseal = |edit: &dyn Fn(&mut Value), revision| {
        let mut config = current.config.clone();
        edit(&mut config);
        Snapshot::seal(config, revision, 1, &current.source_node_id)
    };
    let next = current.config_revision + 1;
    let conflict = reseal(&|c| c["pace_models"]["org-x"] = json!(true), next - 1).unwrap();
    assert_eq!(send(conflict), Err("config_revision_conflict"));
    let unknown = reseal(&|c| c["unlisted"] = json!(1), next).unwrap();
    assert_eq!(send(unknown), Err("unsupported_config_field"));
    let private = reseal(&|c| c["pace_models"]["C:/Users/example"] = json!(true), next);
    assert_eq!(private.unwrap_err().code(), "snapshot_contains_private_data");

    let newer = reseal(&|_| {}, next).unwrap();
    assert_eq!(
        c[BACKUP].receive_config(WORKER, newer.clone()).map(drop),
        Err("peer_not_main")
    );
    assert_eq!(c[MAIN].receive_config(BACKUP, newer).map(drop), Err("peer_not_main"));
    assert_eq!(snapshot(&c[BACKUP]), current);
    assert_eq!(c[BACKUP].config_sync.toggles().load().unwrap(), toggles);
}

#[test]
fn config_sync_worker_needs_main_once_before_it_trusts_backup() {
    let c = Cluster::new();
    c[BACKUP].sync_config();
    let before = c[WORKER].config_sync.toggles().load().unwrap();
    c.online(&[BACKUP, WORKER]);
    c[WORKER].sync_config();
    assert_eq!(status(&c[WORKER])["error"], "main_not_verified");
    assert_eq!(status(&c[WORKER])["fallback_active"], false);
    assert_eq!(c[WORKER].config_sync.toggles().load().unwrap(), before);

    c.online(&[MAIN, BACKUP, WORKER]);
    c[WORKER].sync_config();
    c.online(&[BACKUP, WORKER]);
    c[WORKER].sync_config();
    assert_eq!(status(&c[WORKER])["status"], "fallback_active");

    // The backup cannot relay another source or an unreachable revision.
    let ours = snapshot(&c[WORKER]);
    let other = "b2".repeat(16);
    let far = ours.config_revision + MAX_REVISION_JUMP + 1;
    for (source, revision, code) in [
        (&other, ours.config_revision + 1, "snapshot_not_from_main"),
        (&ours.source_node_id, far, "config_revision_conflict"),
    ] {
        let forged = Snapshot::seal(ours.config.clone(), revision, 1, source).unwrap();
        rewrite(&c[BACKUP], |state| state.snapshot = Some(forged));
        c[WORKER].sync_config();
        assert_eq!(status(&c[WORKER])["error"], code);
        assert_eq!(snapshot(&c[WORKER]), ours);
    }
}

#[test]
fn config_sync_one_bad_peer_does_not_block_the_others() {
    let c = Cluster::new();
    c[MAIN].sync_config();
    let ours = snapshot(&c[MAIN]);
    // The edit below gives Main one more revision before it compares.
    let too_far = ours.config_revision + 1 + MAX_REVISION_JUMP + 1;
    for revision in [too_far, MAX_REVISION] {
        let far = Snapshot::seal(ours.config.clone(), revision, 1, &ours.source_node_id).unwrap();
        rewrite(&c[BACKUP], |state| state.snapshot = Some(far));
        let model = format!("org-{revision}");
        set_model(&c[MAIN], &model);
        c[MAIN].sync_config();
        assert!(has_model(&c[WORKER], &model));
        assert!(!has_model(&c[BACKUP], &model));
        let mut peers = c[MAIN].views();
        assert_eq!(c[MAIN].config_sync_view(&mut peers)["error"], Value::Null);
        let seen = |name| peers.iter().find(|p| p["node_id"] == name).unwrap()["sync_status"].clone();
        assert_eq!((seen(BACKUP), seen(WORKER)), (json!("refused"), json!("in_sync")));
    }
}

#[test]
fn config_sync_main_never_applies_a_copy_from_backup() {
    let c = Cluster::new();
    let first = c[MAIN].config_sync.read().unwrap().unwrap();
    for model in ["org-two", "org-three"] {
        set_model(&c[MAIN], model);
        c[MAIN].sync_config();
    }
    let latest = snapshot(&c[BACKUP]);
    assert_eq!(latest.config_revision, 3);
    // Restore an old copy of Main's files.
    std::fs::remove_file(c[MAIN].config_sync.toggles().path()).unwrap();
    rewrite(&c[MAIN], |state| *state = first);
    c[MAIN].sync_config();
    // Main keeps its restored settings and moves above the revision its peers hold.
    let restored = snapshot(&c[MAIN]);
    assert_eq!(restored.config_revision, latest.config_revision + 1);
    assert!(!has_model(&c[MAIN], "org-three"));

    // A copy that names Main as its source is still not proof that Main made it.
    let mut config = restored.config.clone();
    config["pace_models"]["org-forged"] = json!(true);
    let next = restored.config_revision + 1;
    let forged = Snapshot::seal(config, next, 1, &restored.source_node_id).unwrap();
    rewrite(&c[BACKUP], |state| state.snapshot = Some(forged));
    c[MAIN].sync_config();
    assert!(!has_model(&c[MAIN], "org-forged"));
    assert_eq!(snapshot(&c[MAIN]).config, restored.config);
    for name in [BACKUP, WORKER] {
        assert_eq!(snapshot(&c[name]), snapshot(&c[MAIN]));
        assert!(!has_model(&c[name], "org-three"));
    }
}

#[test]
fn config_sync_reinstalled_main_continues_above_peer_revisions() {
    let c = Cluster::new();
    set_model(&c[MAIN], "org-old");
    c[MAIN].sync_config();
    let before = snapshot(&c[WORKER]);
    std::fs::remove_file(c[MAIN].config_sync.root.join(FILE)).unwrap();
    c[MAIN].set_sync_role(None, Main).unwrap();
    assert!(snapshot(&c[MAIN]).config_revision < before.config_revision);
    c[WORKER].sync_config();
    assert_eq!(status(&c[WORKER])["error"], "stale_config_revision");
    c[MAIN].sync_config();
    let after = snapshot(&c[MAIN]);
    assert!(after.config_revision > before.config_revision);
    assert_eq!(snapshot(&c[WORKER]), after);
}

#[test]
fn config_sync_returning_main_does_not_overwrite_a_promoted_backup() {
    let c = Cluster::new();
    c[MAIN].sync_config();
    c.online(&[BACKUP, WORKER]);
    c[BACKUP].set_sync_role(None, Main).unwrap();
    c[WORKER].set_sync_role(Some(BACKUP), Main).unwrap();
    set_model(&c[BACKUP], "org-promoted");
    c[BACKUP].sync_config();
    let promoted = snapshot(&c[WORKER]);
    assert!(has_model(&c[WORKER], "org-promoted"));

    c.online(&[MAIN, BACKUP, WORKER]);
    set_model(&c[MAIN], "org-returned");
    for _ in 0..2 {
        c[MAIN].sync_config();
        c[BACKUP].sync_config();
        c[WORKER].sync_config();
    }
    assert_eq!(status(&c[MAIN])["error"], "another_main");
    assert_eq!(status(&c[BACKUP])["error"], "another_main");
    assert_eq!(snapshot(&c[WORKER]), promoted);
    assert!(!has_model(&c[WORKER], "org-returned"));

    // The owner resolves it by making the old Main follow the new one.
    c[MAIN].set_sync_role(Some(BACKUP), Main).unwrap();
    c[MAIN].sync_config();
    c[BACKUP].sync_config();
    assert!(has_model(&c[MAIN], "org-promoted"));
    assert_eq!(status(&c[BACKUP])["status"], "in_sync");
}

#[test]
fn status_polls_reuse_the_verified_copy_until_the_file_changes() {
    let c = Cluster::new();
    let sync = &c[MAIN].config_sync;
    let first = sync.read_for_view().unwrap().unwrap();
    assert!(Arc::ptr_eq(&first, &sync.read_for_view().unwrap().unwrap()));
    // Another process may write the file, so a changed one is never served from memory.
    std::fs::write(sync.root.join(FILE), b"{damaged").unwrap();
    assert_eq!(status(&c[MAIN])["error"], "config_sync_store_unavailable");
    std::fs::remove_file(sync.root.join(FILE)).unwrap();
    assert!(sync.read_for_view().unwrap().is_none());
}

#[test]
fn config_sync_status_shows_a_same_size_role_change_within_one_clock_tick() {
    let node = machine();
    let path = node.config_sync.root.join(FILE);
    node.set_sync_role(None, Backup).unwrap();
    assert_eq!(status(&node)["local_role"], "backup");
    let before = std::fs::metadata(&path).unwrap();
    node.set_sync_role(None, Worker).unwrap();
    // Force the same tick, so only clearing the copy can reveal the new role.
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(before.modified().unwrap()).unwrap();
    drop(file);
    let after = std::fs::metadata(&path).unwrap();
    assert_eq!((after.len(), after.modified().unwrap()), (before.len(), before.modified().unwrap()));
    assert_eq!(status(&node)["local_role"], "worker");
}

#[test]
fn config_sync_failed_state_write_leaves_toggles_untouched() {
    let c = Cluster::new();
    let backup = &c[BACKUP];
    set_model(&c[MAIN], "org-model");
    c[MAIN].config_sync.publish(None).unwrap();
    let next = snapshot(&c[MAIN]);
    let path = backup.config_sync.root.join(FILE);
    let before = backup.config_sync.toggles().load().unwrap();
    let result = backup.config_sync.accept(next, |_| {
        // Runs after the state is read. A directory here makes the save fail.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        true
    });
    assert_eq!(result, Err(UNAVAILABLE));
    assert_eq!(backup.config_sync.toggles().load().unwrap(), before);
}

#[test]
fn config_sync_failed_apply_restores_the_saved_state() {
    let c = Cluster::new();
    let backup = &c[BACKUP];
    let saved = backup.config_sync.read().unwrap();
    set_model(&c[MAIN], "org-model");
    c[MAIN].config_sync.publish(None).unwrap();
    let next = snapshot(&c[MAIN]);
    let toggles = backup.config_sync.toggles().path();
    std::fs::write(&toggles, b"{damaged").unwrap();
    assert_eq!(backup.receive_config(MAIN, next).map(drop), Err("store_unavailable"));
    assert_eq!(backup.config_sync.read().unwrap(), saved);
    assert!(locked(&backup.config_sync.live).bases.is_empty());
    assert_eq!(std::fs::read(&toggles).unwrap(), b"{damaged");
}
