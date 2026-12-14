use super::*;
use crate::{
    storage::tests::RedirectGuard,
    workspace_lease::{GLOBAL_COORDINATOR, ReservationKind},
    worktrees::tests::{TempGitFixture, run_test_git},
};
fn fixture() -> (TempGitFixture, WorktreeService, PathBuf) {
    let f = TempGitFixture::new("fw-cleanup");
    let svc = WorktreeService::new(&f.worktree_root, &f.repo).unwrap();
    run_test_git(&f.repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    svc.create("wt_gc", "feat/gc", None, None).unwrap();
    let path = f.worktree_root.join("wt_gc");
    (f, svc, path)
}
fn prune(s: &WorktreeService, dry_run: bool) -> Summary {
    s.prune(Request {
        dry_run,
        min_idle_secs: Some(0),
    })
    .unwrap()
}
#[test]
fn ttl_preview_then_remove() {
    let (f, s, p) = fixture();
    s.prune(Request {
        dry_run: false,
        min_idle_secs: None,
    })
    .unwrap();
    assert!(p.exists());
    let preview = prune(&s, true);
    assert_eq!(preview.candidates, ["wt_gc"]);
    assert_eq!(preview.removed_count, 0);
    assert!(p.exists());
    assert_eq!(prune(&s, false).removed_count, 1);
    assert!(!p.exists());
    assert!(f.repo.join("README.md").exists());
    assert_eq!(s.last_prune().unwrap().removed_count, 1);
}
#[test]
fn dirty_then_unpushed() {
    let (_f, s, p) = fixture();
    fs::write(p.join("new.txt"), "hello").unwrap();
    assert_eq!(prune(&s, false).skipped_dirty, 1);
    run_test_git(&p, &["add", "new.txt"]);
    run_test_git(&p, &["commit", "-m", "local"]);
    assert_eq!(prune(&s, false).skipped_unpushed, 1);
    assert!(p.exists());
}
#[test]
fn delegate_reservation_blocks_cleanup() {
    let (_f, s, p) = fixture();
    let _hold = GLOBAL_COORDINATOR.reserve(&p, ReservationKind::Delegate);
    assert_eq!(prune(&s, false).skipped_active, 1);
    assert!(p.exists());
}
#[test]
fn redirects_and_orphans() {
    let (f, s, p) = fixture();
    let _escape = RedirectGuard::new(p.join("redirect"), &f.outside);
    let _root = RedirectGuard::new(f.worktree_root.join("escape"), &f.outside);
    let empty = f.worktree_root.join("old");
    fs::create_dir(&empty).unwrap();
    fs::write(f.outside.join("keep"), "important").unwrap();
    assert_eq!(prune(&s, false).removed_count, 1);
    assert!(!empty.exists());
    assert!(p.exists() && f.outside.join("keep").exists());
    assert!(validate_worktree_id("../outside").is_err());
}
#[test]
fn slot_keys_block_descendants() {
    let (f, _s, p) = fixture();
    fs::write(
        f.base.join(slots::INPUT_FILE),
        serde_json::json!({"snapshot":{"active_conflict_keys":[p.join("src")]}}).to_string(),
    )
    .unwrap();
    assert!(claimed(&f.base, &p));
}

#[test]
fn persisted_delegate_and_summary_survive_restart() {
    use crate::threads::{NewDelegate, ThreadStore};
    let (f, svc, path) = fixture();
    let store = ThreadStore::open(&f.base).unwrap();
    let parent = store.ensure_main_console().unwrap();
    store
        .create_delegate(
            NewDelegate {
                id: None,
                parent_thread_id: parent.id,
                provider: "codex".into(),
                model: "test".into(),
                worktree: Some(path.to_string_lossy().into_owned()),
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let sessions = Arc::new(SessionService::without_runner(store));
    let service = Arc::new(svc);
    service.start_cleanup(&f.base, &sessions, false).unwrap();
    assert_eq!(prune(&service, false).skipped_active, 1);
    assert!(path.exists());
    let fresh = Arc::new(WorktreeService::new(&f.worktree_root, &f.repo).unwrap());
    fresh.start_cleanup(&f.base, &sessions, false).unwrap();
    assert_eq!(fresh.last_prune().unwrap().skipped_active, 1);
}
#[test]
fn configured_upstream_must_contain_head() {
    let (f, s, p) = fixture();
    run_test_git(&p, &["remote", "add", "origin", f.repo.to_str().unwrap()]);
    run_test_git(&p, &["branch", "--set-upstream-to=origin/main"]);
    run_test_git(&p, &["commit", "--allow-empty", "-m", "ahead"]);
    run_test_git(&p, &["update-ref", "refs/remotes/origin/other", "HEAD"]);
    assert_eq!(prune(&s, false).skipped_unpushed, 1);
    run_test_git(&p, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    assert_eq!(prune(&s, false).removed_count, 1);
}

#[test]
fn periodic_worker_uses_configured_grace() {
    let (f, _, path) = fixture();
    let config = WorktreeConfig::from_json(&serde_json::json!({
        "enabled":true, "worktree_root":f.worktree_root, "default_repo":f.repo,
        "min_idle_secs":1, "prune_interval_secs":1
    }))
    .unwrap();
    let service = Arc::new(config.build_service().unwrap().unwrap());
    let store = crate::threads::ThreadStore::open(&f.base).unwrap();
    let sessions = Arc::new(SessionService::without_runner(store));
    service.start_cleanup(&f.base, &sessions, false).unwrap();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        if service.last_prune().is_some_and(|s| s.removed_count == 1) {
            assert!(!path.exists());
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no removal, last summary {:?}", service.last_prune());
}
