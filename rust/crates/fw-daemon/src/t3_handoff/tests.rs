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
        pending_project: None,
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
    assert_eq!(accept(&mut rows, B, A, r.clone()), Err(STALE));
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
            Some("new-thread".into())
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
            None
        }),
        Err("t3_launch_unconfirmed")
    );
    let pending = load(root).unwrap().remove(0);
    assert!(resume(root, &pending, "other", false, |_, _| panic!()).is_err());
    resume(root, &pending, "p", false, |_, key| {
        assert_eq!(key, request);
        Some("new-thread".into())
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
    assert!(!send_allowed(source.path(), &id));
    grant.checkpoint.auto_failover = true;
    persist(standby.path(), grant.clone());
    assert!(send_allowed(standby.path(), &id));
    resume(standby.path(), &grant, "local-project", true, |_, _| {
        Some("continued".into())
    })
    .unwrap();
    let receipt = load(standby.path()).unwrap().remove(0);
    assert!(accept(&mut vec![record()], A, B, receipt.clone()).is_err());
    assert!(update(source.path(), |rows| accept(rows, A, C, receipt.clone())).is_err());
    update(source.path(), |rows| accept(rows, A, B, receipt.clone())).unwrap();
    assert_eq!(
        update(source.path(), |rows| accept(rows, A, B, receipt)),
        Err(STALE)
    );
    let primary = load(source.path()).unwrap().remove(0);
    assert_eq!(primary.checkpoint.tombstone_target_node.as_deref(), Some(B));
    assert_eq!(
        primary.checkpoint.resumed_thread_id.as_deref(),
        Some("continued")
    );
    assert!(!send_allowed(source.path(), &id));
    assert!(send_allowed(source.path(), "unrelated"));
}

#[test]
fn stopping_and_corrupt_store_block_sends() {
    let dir = TempDir::new("t3-fence");
    let mut r = record();
    r.originated_here = true;
    r.stopping = true;
    persist(dir.path(), r);
    assert!(!send_allowed(dir.path(), "mcp:launch:example"));
    storage::atomic_private(&dir.path().join(FILE), b"{}").unwrap();
    assert!(!send_allowed(dir.path(), "unrelated"));
    assert!(update(dir.path(), |_| Ok(())).is_err());
}
