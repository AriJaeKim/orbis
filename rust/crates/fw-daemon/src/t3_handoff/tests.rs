use super::*;
use crate::storage::tests::TempDir;
const A: &str = "source.tailnet.example";
const B: &str = "standby.tailnet.example";
const C: &str = "other.tailnet.example";

fn record() -> Record {
    Record {
        checkpoint: Checkpoint {
            source_node: A.into(),
            source_thread_id: "mcp:launch:example".into(),
            title: "Test thread".into(),
            repo_remote_url: "https://git.example/team/repo".into(),
            branch: "feature/work".into(),
            head_sha: "a".repeat(40),
            bookmark_sha256: None,
            generation: None,
            ml_tainted: false,
            handoff_summary: "Check test coverage".into(),
            auto_failover: false,
            epoch: 7,
            active_node: A.into(),
            tombstone_target_node: None,
            resumed_thread_id: None,
            updated_at_secs: 42,
        },
        standby: B.into(),
        originated_here: false,
        stopping: false,
        snapshot_pending: false,
        pending_project: None,
        profile_pending: false,
        unacked: false,
        receipt_acked: false,
        dismissed: false,
    }
}
fn release() -> Record {
    let mut r = record();
    r.checkpoint.epoch += 1;
    r.checkpoint.tombstone_target_node = Some(B.into());
    r
}

#[test]
fn sanitized_before_persistence_and_readback() {
    let dir = TempDir::new("t3-redact");
    let mut r = record();
    r.checkpoint.title = r"notes C:\private\file.txt".into();
    r.checkpoint.handoff_summary = "password=not-for-export\n/var/private/.config".into();
    update(dir.path(), |rows| accept(rows, B, A, r)).unwrap();
    let raw = String::from_utf8(storage::read(&dir.path().join(FILE), MAX_BYTES).unwrap()).unwrap();
    for leak in ["private", "not-for-export", "file.txt"] {
        assert!(!raw.contains(leak));
    }
    assert_eq!(load(dir.path()).unwrap().len(), 1);
    let mut c = record().checkpoint;
    c.handoff_summary = "password=not-for-export".into();
    c.sanitize().unwrap();
    assert!(!c.handoff_summary.contains("not-for-export"));
}

#[test]
fn invalid_hosts_paths_credentials_and_bounds_fail_closed() {
    assert!(record().valid());
    for bad in [
        "evil.example",
        "127.0.0.1",
        "bad..tailnet.example",
        "-bad.tailnet.example",
        "file:///root",
    ] {
        assert!(!host(bad));
    }
    for url in [
        "https://user:pass@git.example/team/repo",
        "file:///Users/example",
        "https://git.example/team/repo?key=value",
    ] {
        assert!(remote(url).is_none());
    }
    assert_eq!(
        remote("git@git.example:team/repo.git").unwrap(),
        record().checkpoint.repo_remote_url
    );
    let mut c = record().checkpoint;
    c.handoff_summary = "\u{e9}".repeat(SUMMARY_BYTES / 2 + 1);
    assert_eq!(c.sanitize(), Err(INVALID));
    let mut r = record();
    r.checkpoint.source_thread_id = "C:/private".into();
    assert!(!r.valid());
    assert_eq!(
        validate(&vec![record(); MAX_ROWS + 1]),
        Err("t3_checkpoint_capacity")
    );
    assert_eq!(validate(&[record(), record()]), Err(INVALID));
    let mut c = record().checkpoint;
    c.epoch = u64::MAX;
    assert_eq!(c.next(), Err(STALE));
}

#[test]
fn sender_cannot_arm_takeover_or_replay_or_redirect_a_grant() {
    let mut rows = Vec::new();
    let mut r = record();
    r.checkpoint.auto_failover = true;
    assert_eq!(accept(&mut rows, B, C, r.clone()), Err(INVALID));
    accept(&mut rows, B, A, r.clone()).unwrap();
    assert!(!rows[0].checkpoint.auto_failover);
    assert_eq!(accept(&mut rows, B, A, r.clone()), Ok(()));
    assert_eq!(rows.len(), 1);
    r.checkpoint.epoch -= 1;
    assert_eq!(accept(&mut rows, B, A, r), Err(STALE));
    rows[0].checkpoint.auto_failover = true;
    assert_eq!(accept(&mut rows, C, A, release()), Err(INVALID));
    accept(&mut rows, B, A, release()).unwrap();
    assert!(rows[0].checkpoint.auto_failover);
    let mut forged = record();
    forged.checkpoint.epoch = 100;
    assert_eq!(accept(&mut rows, B, A, forged), Err(INVALID));
}

fn persist(dir: &Path, r: Record) {
    update(dir, |rows| {
        rows.push(r);
        Ok(())
    })
    .unwrap();
}

#[test]
fn manual_default_requires_stop_even_when_offline_and_is_single_use() {
    let dir = TempDir::new("t3-manual");
    let root = dir.path();
    persist(root, record());
    assert!(resume(root, &record(), "p", false, |_, _| panic!()).is_err());
    update(root, |rows| accept(rows, B, A, release())).unwrap();
    assert!(resume(root, &release(), "p", true, |_, _| panic!()).is_err());
    assert_eq!(
        resume(root, &release(), "p", false, |_, key| {
            assert_eq!(key, "failover:mcp:launch:example:9");
            Ok("new-thread".into())
        })
        .unwrap(),
        "new-thread"
    );
    assert!(resume(root, &release(), "p", false, |_, _| panic!()).is_err());
    let r = load(root).unwrap().remove(0);
    assert_eq!(r.checkpoint.active_node, B);
    assert_eq!(r.checkpoint.epoch, 9);
}

#[test]
fn ambiguous_launch_pins_project_and_reuses_request_id() {
    let dir = TempDir::new("t3-retry");
    let root = dir.path();
    persist(root, release());
    let mut request = String::new();
    assert_eq!(
        resume(root, &release(), "p", false, |_, key| {
            request = key.to_owned();
            Err("t3_launch_unconfirmed")
        }),
        Err("t3_launch_unconfirmed")
    );
    let pending = load(root).unwrap().remove(0);
    assert!(resume(root, &pending, "other", false, |_, _| panic!()).is_err());
    resume(root, &pending, "p", false, |_, key| {
        assert_eq!(key, request);
        Ok("new-thread".into())
    })
    .unwrap();
}

#[test]
fn automatic_takeover_and_wake_receipt_fence_the_primary() {
    let source = TempDir::new("t3-source");
    let standby = TempDir::new("t3-standby");
    let mut grant = release();
    let id = grant.checkpoint.source_thread_id.clone();
    let mut original = grant.clone();
    original.originated_here = true;
    persist(source.path(), original);
    assert_eq!(send_allowed(source.path(), &id), Ok(false));
    grant.checkpoint.auto_failover = true;
    persist(standby.path(), grant.clone());
    assert_eq!(send_allowed(standby.path(), &id), Ok(true));
    resume(standby.path(), &grant, "local-project", true, |_, _| {
        Ok("continued".into())
    })
    .unwrap();
    let receipt = load(standby.path()).unwrap().remove(0);
    assert!(accept(&mut vec![record()], A, B, receipt.clone()).is_err());
    assert!(update(source.path(), |rows| accept(rows, A, C, receipt.clone())).is_err());
    update(source.path(), |rows| accept(rows, A, B, receipt.clone())).unwrap();
    // A replayed receipt is acknowledged and changes nothing.
    let settled = load(source.path()).unwrap();
    update(source.path(), |rows| accept(rows, A, B, receipt)).unwrap();
    assert!(load(source.path()).unwrap() == settled);
    let primary = load(source.path()).unwrap().remove(0);
    assert_eq!(primary.checkpoint.tombstone_target_node.as_deref(), Some(B));
    assert_eq!(
        primary.checkpoint.resumed_thread_id.as_deref(),
        Some("continued")
    );
    assert_eq!(send_allowed(source.path(), &id), Ok(false));
    assert_eq!(send_allowed(source.path(), "unrelated"), Ok(true));
}

pub(crate) fn start_drain(dir: &Path, thread: &str) {
    let mut r = record();
    r.checkpoint.source_thread_id = thread.to_owned();
    r.originated_here = true;
    r.stopping = true;
    persist(dir, r);
}

#[test]
fn stopping_and_corrupt_store_block_sends() {
    let dir = TempDir::new("t3-fence");
    start_drain(dir.path(), "mcp:launch:example");
    assert_eq!(send_allowed(dir.path(), "mcp:launch:example"), Ok(false));
    storage::atomic_private(&dir.path().join(FILE), b"{}").unwrap();
    assert_eq!(send_allowed(dir.path(), "unrelated"), Err(UNAVAILABLE));
    assert!(update(dir.path(), |_| Ok(())).is_err());
}

#[test]
fn sixty_five_mirror_resume_forget_cycles_reclaim_both_stores() {
    let source = TempDir::new("t3-cycles-source");
    let standby = TempDir::new("t3-cycles-standby");
    for i in 0..65 {
        let mut mirror = record();
        mirror.originated_here = true;
        mirror.checkpoint.source_thread_id = format!("thread-{i}");
        persist(source.path(), mirror.clone());
        update(standby.path(), |rows| accept(rows, B, A, mirror)).unwrap();
        let grant = update(source.path(), |rows| {
            rows[0].checkpoint.tombstone_target_node = Some(B.into());
            rows[0].checkpoint.epoch += 1;
            Ok(rows[0].clone())
        })
        .unwrap();
        update(standby.path(), |rows| accept(rows, B, A, grant)).unwrap();
        let ready = load(standby.path()).unwrap().remove(0);
        resume(standby.path(), &ready, "project", false, |_, _| {
            Ok(format!("new-{i}"))
        })
        .unwrap();
        let receipt = load(standby.path()).unwrap().remove(0);
        update(source.path(), |rows| accept(rows, A, B, receipt.clone())).unwrap();
        forget(source.path(), A, &load(source.path()).unwrap()[0]).unwrap();
        runtime::receipt_delivered(standby.path(), &receipt, runtime::outbox::Delivery::Acked)
            .unwrap();
        let settled = load(standby.path()).unwrap().remove(0);
        forget(standby.path(), B, &settled).unwrap();
    }
    for dir in [source, standby] {
        assert!(load(dir.path()).unwrap().is_empty());
    }
}

#[test]
fn forget_and_cancel_are_direction_epoch_and_state_bound() {
    let dir = TempDir::new("t3-cancel");
    let root = dir.path();
    let mut source = record();
    source.originated_here = true;
    persist(root, source.clone());
    assert!(forget(root, B, &source).is_err());
    forget(root, A, &source).unwrap();
    persist(root, record());
    assert!(forget(root, B, &record()).is_err());
    let cancel = |sender, epoch| {
        update(root, |rows| {
            cancel_mirror(
                rows,
                B,
                sender,
                Cancel {
                    source_thread_id: record().checkpoint.source_thread_id,
                    epoch,
                },
            )
        })
    };
    cancel(C, 7).unwrap();
    assert_eq!(cancel(A, 6), Err(STALE));
    assert_eq!(load(root).unwrap().len(), 1);
    cancel(A, 7).unwrap();
    assert!(load(root).unwrap().is_empty());
    persist(root, release());
    assert_eq!(cancel(A, 9), Err(STALE));
    assert!(forget(root, B, &release()).is_err());
    let mut released = release();
    released.originated_here = true;
    update(root, |rows| {
        rows[0] = released.clone();
        Ok(())
    })
    .unwrap();
    assert!(forget(root, A, &released).is_err());
}

#[test]
fn retention_reclaims_only_expired_finished_rows_before_capacity_check() {
    let dir = TempDir::new("t3-expiry");
    let mut rows = Vec::new();
    for i in 0..MAX_ROWS {
        let mut r = release();
        r.checkpoint.source_thread_id = format!("id-{i}");
        if i < 2 {
            r.checkpoint.active_node = B.into();
            r.checkpoint.resumed_thread_id = Some("resumed".into());
            r.originated_here = i == 0;
            if i == 1 {
                r.checkpoint.updated_at_secs = chrono::Utc::now().timestamp();
            }
        }
        rows.push(r);
    }
    storage::atomic_private(&dir.path().join(FILE), &serde_json::to_vec(&rows).unwrap()).unwrap();
    persist(dir.path(), record());
    let kept = load(dir.path()).unwrap();
    assert_eq!(kept.len(), MAX_ROWS);
    assert_eq!(kept[0].checkpoint.source_thread_id, "id-1");
}

#[test]
fn shutdown_fences_auto_rows_before_a_single_blocking_call() {
    use std::time::{Duration, Instant};
    let dir = TempDir::new("t3-shutdown");
    let mut r = record();
    r.originated_here = true;
    persist(dir.path(), r.clone());
    r.checkpoint.auto_failover = true;
    for id in ["one", "two"] {
        r.checkpoint.source_thread_id = id.into();
        persist(dir.path(), r.clone());
    }
    let queued = runtime::queue_shutdown(dir.path()).unwrap();
    assert_eq!(queued.len(), 2);
    assert!(queued.iter().all(|r| r.stopping && r.snapshot_pending));
    assert!(forget(dir.path(), A, &queued[0]).is_err());
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let start = Instant::now();
    runtime::bounded_drain(Duration::from_millis(30), move |_| {
        let _ = rx.recv_timeout(Duration::from_secs(3));
    });
    assert!(start.elapsed() < Duration::from_secs(2));
    drop(tx);
    let saved = load(dir.path()).unwrap();
    assert!(!saved[0].stopping);
    assert!(saved[1..] == queued);
}

#[test]
fn unlinked_source_can_still_view_and_cancel_a_local_mirror_without_t3() {
    use crate::live_routes::{
        FleetPeer, FleetPeersBackend, LiveServices, parse_tailscale_status_json,
    };
    struct Nodes;
    impl FleetPeersBackend for Nodes {
        fn list_peers(&self) -> Vec<FleetPeer> {
            parse_tailscale_status_json(
                br#"{"Self":{"HostName":"source","Online":true,
                "DNSName":"source.tailnet.example.","TailscaleIPs":["100.64.0.2"]}}"#,
            )
        }
    }
    let dir = TempDir::new("t3-unlinked");
    let mut live = LiveServices::new().with_fleet_peers(std::sync::Arc::new(Nodes));
    let root = dir.path();
    live.daemon_dir = Some(root.into());
    let balancer = crate::workload_balancer::WorkloadBalancer::new(root.into());
    let mut mirror = record();
    mirror.originated_here = true;
    persist(root, mirror);
    reload(&live, false);
    let view = view(&live, false).unwrap();
    let c = &view["checkpoints"][0]["checkpoint"];
    let request = serde_json::from_value(serde_json::json!({
        "source_thread_id":c["source_thread_id"],"epoch":c["epoch"],"source_node":c["source_node"]
    }))
    .unwrap();
    let result = action(&live, &balancer, "scope=t3_forget", request).unwrap();
    assert_eq!(result["forgotten"], true);
    assert_eq!(result["peer_notified"], false);
    assert!(load(root).unwrap().is_empty());
}

#[test]
fn bookmark_checkpoint_survives_fenced_launch_retry() {
    use crate::threads::{ThreadKey, ThreadStore, bookmark::ThreadBookmarkSaveRequest};
    let dir = TempDir::new("bookmark-takeover");
    let root = dir.path();
    let mut grant = release();
    let store = ThreadStore::open(root).unwrap();
    let source = ThreadKey::parse("t3:mcp:launch:example").unwrap();
    let target = ThreadKey::parse("t3:continued").unwrap();
    let input: ThreadBookmarkSaveRequest = serde_json::from_value(serde_json::json!({"summary":"Review embeddings"})).unwrap();
    let v = store.save_bookmark(&source, input.into(), chrono::Utc::now()).unwrap();
    crate::t3_chat::transfer::prefer_bookmark(root, root, &mut grant.checkpoint).unwrap();
    let sha = v.bookmark.content_sha256;
    assert_eq!(grant.checkpoint.handoff_summary, "Review embeddings");
    persist(root, grant.clone());
    let result = resume(root, &grant, "project", false, |c, key| {
        let args = crate::t3_chat::transfer::launch_args("project", c, key, true);
        let off = crate::t3_chat::transfer::launch_args("project", c, key, false);
        assert!(off.get("modelSelection").is_none());
        assert!(crate::t3_chat::transfer::excluded(c));
        assert!(args["message"].as_str().unwrap().contains(&sha));
        assert!(args["message"].as_str().unwrap().contains("generation"));
        assert_eq!(args["modelSelection"]["instanceId"], "codex");
        Err("t3_runtime_restricted")
    });
    assert_eq!(result, Err("t3_runtime_restricted"));
    assert!(store.thread_profile(&target).unwrap().runtime.restored_bookmark_sha.is_none());
    let pending = load(root).unwrap().remove(0);
    resume(root, &pending, "project", false, |_, _| Ok("continued".into())).unwrap();
    let runtime = store.thread_profile(&target).unwrap().runtime;
    assert_eq!(runtime.restored_bookmark_sha, Some(sha));
    assert_eq!(runtime.generation, v.bookmark.generation);
}

mod reconciliation;
mod retry;
mod round3;
mod round4;
mod round5;
