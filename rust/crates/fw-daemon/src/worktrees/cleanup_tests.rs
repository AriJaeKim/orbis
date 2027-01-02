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
fn age(path: &Path) {
    let m = fs::symlink_metadata(path).unwrap();
    if storage::is_reparse_or_symlink(&m) {
        return;
    }
    if m.is_dir() {
        for e in fs::read_dir(path).unwrap() {
            age(&e.unwrap().path())
        }
    }
    let mut opts = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.write(true).access_mode(0x100).custom_flags(0x02000000);
    }
    #[cfg(not(windows))]
    opts.read(true);
    opts.open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(120))
        .unwrap();
}
fn age_fixture(s: &WorktreeService) {
    age(s.worktree_root());
    age(&s.project_paths()[0].join(".git/worktrees"));
}
fn prune(s: &WorktreeService, dry_run: bool) -> Summary {
    age_fixture(s);
    s.prune(Request {
        dry_run,
        min_idle_secs: Some(60),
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
    assert!(
        !store
            .all_delegates(|| false, |_| panic!("read after deadline"))
            .unwrap()
    );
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
        "min_idle_secs":60, "prune_interval_secs":1
    }))
    .unwrap();
    let service = Arc::new(config.build_service().unwrap().unwrap());
    let store = crate::threads::ThreadStore::open(&f.base).unwrap();
    let sessions = Arc::new(SessionService::without_runner(store));
    age_fixture(&service);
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

#[test]
fn local_upstream_is_not_remote_coverage() {
    let (_f, s, p) = fixture();
    run_test_git(&p, &["commit", "--allow-empty", "-m", "private"]);
    run_test_git(&p, &["branch", "local-base"]);
    run_test_git(&p, &["branch", "--set-upstream-to=local-base"]);
    assert_eq!(prune(&s, false).skipped_unpushed, 1);
    assert!(p.exists());
}
#[test]
fn nonlocal_volume_allows_creation_and_listing_but_blocks_removal() {
    NONLOCAL_VOLUME.set(true);
    let (_f, svc, path) = fixture();
    assert_eq!(svc.list().unwrap().len(), 1);
    assert!(matches!(
        svc.prune(Request {
            dry_run: false,
            min_idle_secs: Some(60)
        }),
        Err(WorktreeError::Conflict(_))
    ));
    for force in [false, true] {
        assert!(matches!(
            svc.remove("wt_gc", force),
            Err(WorktreeError::Conflict(_))
        ));
    }
    assert!(path.is_dir());
    NONLOCAL_VOLUME.set(false);
}

#[test]
fn drive_types_fail_closed() {
    for kind in 0..=8 {
        assert_eq!(local_drive(kind), kind == 3 || kind == 6)
    }
}

#[test]
fn busy_orphan_is_not_removed() {
    let (f, s, p) = fixture();
    let orphan = f.worktree_root.join("empty");
    fs::create_dir(&orphan).unwrap();
    let _lease = GLOBAL_COORDINATOR.acquire_lease(&orphan);
    let _hold = GLOBAL_COORDINATOR.reserve(&p, ReservationKind::TurnStart);
    assert_eq!(prune(&s, false).skipped_active, 2);
    assert!(orphan.exists() && p.exists());
}

#[test]
fn lock_marker_survives_grace() {
    let (_f, s, p) = fixture();
    run_test_git(
        &s.project_paths()[0],
        &["worktree", "lock", p.to_str().unwrap()],
    );
    assert_eq!(prune(&s, false).removed_count, 0);
    assert!(p.exists());
}

#[test]
fn budget_stops_nested_git_before_spawn() {
    END.set(Some(Instant::now()));
    let _budget = Budget;
    assert!(matches!(
        run_git_bounded_with_timeout(Command::new("does-not-exist"), 1, 1, Duration::from_secs(5)),
        Err(WorktreeError::Conflict(_))
    ));
}

#[test]
fn equivalent_claim_paths_overlap() {
    let target = Path::new(r"C:\managed\wt_gc");
    for claim in [
        r"C:\managed\.\wt_gc",
        r"C:\managed\\wt_gc\",
        r"\\?\C:\managed\wt_gc",
    ] {
        assert!(overlaps(target, claim));
    }
}

fn interrupt(svc: &WorktreeService) -> PathBuf {
    let original = svc.worktree_root().join("wt_gc");
    // Older Git lists relative gitdir backlinks verbatim. Use the known
    // fixture registration so recovery itself handles that spelling.
    let admin = svc.project_paths()[0].join(".git/worktrees/wt_gc");
    let hidden = svc.worktree_root().join(".orbis-gc-deleting-interrupted");
    Record::write(
        &admin,
        &original,
        &hidden,
        &Directory::capture(&original).unwrap(),
        inventory(&original).unwrap(),
    )
    .unwrap();
    fs::rename(original, &hidden).unwrap();
    hidden
}

#[test]
fn prefix_alone_never_authorizes_recovery() {
    let (f, svc, _) = fixture();
    let hidden = f
        .worktree_root
        .join(".orbis-gc-deleting-7ea443c8-dc90-4a10-9b7a-45f3c1dc317d");
    fs::create_dir_all(hidden.join("nested")).unwrap();
    fs::write(hidden.join("nested/file"), "private").unwrap();
    let _hold = svc.reserve_verification("wt_gc").unwrap();
    assert_eq!(prune(&svc, false).skipped_unknown, 1);
    assert_eq!(fs::read(hidden.join("nested/file")).unwrap(), b"private");
}

#[test]
fn resumes_interrupted_quarantine_only_after_guard_and_verification_release() {
    let (f, svc, _) = fixture();
    let hidden = interrupt(&svc);
    let fresh = WorktreeService::new(&f.worktree_root, &f.repo).unwrap();
    let guard = QuarantineGuard::acquire(&hidden).unwrap();
    assert!(QuarantineGuard::acquire(&hidden).is_none());
    assert_eq!(prune(&fresh, false).removed_count, 0);
    drop(guard);
    let reservation = svc.reserve_verification("wt_gc").unwrap();
    assert_eq!(prune(&fresh, false).skipped_active, 1);
    drop(reservation);
    let preview = prune(&fresh, true);
    assert_eq!(preview.removed_count, 0);
    assert_eq!(
        preview.candidates,
        [hidden.file_name().unwrap().to_str().unwrap()]
    );
    assert!(hidden.join("README.md").exists());
    assert_eq!(prune(&fresh, false).removed_count, 1);
    assert!(!hidden.exists());
    assert!(!run_test_git(&f.repo, &["worktree", "list"]).contains("wt_gc"));
}

#[test]
fn recovery_refuses_replacement_directory_even_with_valid_record() {
    let (f, svc, _) = fixture();
    let hidden = interrupt(&svc);
    let admin = svc.project_paths()[0].join(".git/worktrees/wt_gc");
    let record = Record::read(&admin).unwrap();
    drop(record.pin_hidden().unwrap());
    fs::rename(&hidden, f.outside.join("original")).unwrap();
    fs::create_dir(&hidden).unwrap();
    fs::write(hidden.join("keep"), "replacement").unwrap();
    assert!(resume_quarantine(svc.worktree_root(), &record).is_err());
    assert_eq!(prune(&svc, false).skipped_unknown, 1);
    assert_eq!(fs::read(hidden.join("keep")).unwrap(), b"replacement");
}

#[test]
fn recovery_honors_shared_state_and_claims_on_both_paths() {
    let (f, svc, original) = fixture();
    let hidden = interrupt(&svc);
    let sessions = Arc::new(SessionService::without_runner(
        crate::threads::ThreadStore::open(&f.base).unwrap(),
    ));
    let shared = Arc::new(svc);
    let summary = f.base.join(SUMMARY);
    fs::write(&summary, b"primary").unwrap();
    shared.start_cleanup(&f.base, &sessions, true).unwrap();
    assert_eq!(prune(&shared, false).skipped_active, 1);
    assert!(prune(&shared, true).candidates.is_empty());
    assert_eq!(fs::read(&summary).unwrap(), b"primary");
    let local = Arc::new(WorktreeService::new(&f.worktree_root, &f.repo).unwrap());
    local.start_cleanup(&f.base, &sessions, false).unwrap();
    for path in [&hidden, &original] {
        fs::write(
            f.base.join(slots::INPUT_FILE),
            serde_json::json!({"snapshot":{"active_conflict_keys":[path]}}).to_string(),
        )
        .unwrap();
        assert_eq!(prune(&local, false).skipped_active, 1);
        assert!(hidden.join("README.md").exists());
    }
}

#[test]
fn unregisters_only_selected_checkout() {
    let (f, svc, _) = fixture();
    let missing = f.outside.join("offline");
    run_test_git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--detach",
            missing.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::rename(missing, f.outside.join("unmounted")).unwrap();
    assert_eq!(prune(&svc, false).removed_count, 1);
    let list = run_test_git(&f.repo, &["worktree", "list", "--porcelain"]);
    assert!(
        list.contains("offline") && !list.contains("wt_gc"),
        "{list}"
    );
}

#[test]
fn verification_reservation_blocks_cleanup_and_conflicts_with_removal() {
    let (_f, svc, path) = fixture();
    let reservation = svc.reserve_verification("wt_gc").unwrap();
    assert_eq!(prune(&svc, false).skipped_active, 1);
    assert!(path.exists());
    drop(reservation);
    let _hold = GLOBAL_COORDINATOR.reserve(&path, ReservationKind::Restore);
    assert!(matches!(
        svc.verify("wt_gc", &"0".repeat(40), 100, Duration::from_secs(1)),
        Err(WorktreeError::Conflict(_))
    ));
}

#[test]
fn refuses_hidden_tracked_changes() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let (_f, svc, path) = fixture();
        run_test_git(&path, &["update-index", flag, "README.md"]);
        fs::write(path.join("README.md"), "private").unwrap();
        assert!(run_test_git(&path, &["status", "--porcelain"]).is_empty());
        assert_eq!(prune(&svc, false).removed_count, 0, "{flag}");
        assert!(
            matches!(svc.remove("wt_gc", false), Err(WorktreeError::Conflict(_))),
            "{flag}"
        );
        assert_eq!(fs::read(path.join("README.md")).unwrap(), b"private");
    }
}

#[test]
fn rejects_gitlinks_without_gitmodules_and_untracked_nested_git_metadata() {
    let (f, svc, path) = fixture();
    let sha = run_test_git(&path, &["rev-parse", "HEAD"]);
    run_test_git(
        &path,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            sha.trim(),
            "sub",
        ],
    );
    run_test_git(&path, &["commit", "-m", "gitlink"]);
    run_test_git(&path, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    fs::create_dir_all(path.join("sub")).unwrap();
    assert_eq!(prune(&svc, false).skipped_active, 1);
    assert!(matches!(
        svc.remove("wt_gc", false),
        Err(WorktreeError::Conflict(_))
    ));
    assert!(path.exists() && !path.join(".gitmodules").exists());
    run_test_git(&path, &["reset", "--hard", sha.trim()]);
    fs::create_dir_all(path.join("nested/.git")).unwrap();
    age_fixture(&svc);
    assert!(!idle(&path, Duration::from_secs(60), 0, &mut {
        MAX_REMOVE_WALK_ENTRIES
    }));
    assert_eq!(prune(&svc, false).removed_count, 0);
    assert!(f.worktree_root.join("wt_gc/nested/.git").exists());
}

#[test]
fn manual_removal_preserves_deep_nested_git_metadata() {
    let (_f, svc, path) = fixture();
    let nested = path.join("a/b/.git");
    fs::create_dir_all(&nested).unwrap();
    assert!(run_test_git(&path, &["status", "--porcelain", "--untracked-files=all"]).is_empty());
    assert!(matches!(
        svc.remove("wt_gc", false),
        Err(WorktreeError::Conflict(_))
    ));
    assert!(nested.is_dir());
}

#[test]
fn poisoned_runner_count_blocks_cleanup() {
    use crate::runner::*;
    struct Runner(Mutex<usize>);
    impl AgentRunner for Runner {
        fn active_delegate_count(&self) -> Option<usize> {
            self.0.lock().ok().map(|n| *n)
        }
        fn start(
            &self,
            _: &RunRequest,
            _: &CommandPlan,
            _: Arc<dyn CompletionSink>,
        ) -> Result<RunHandle, RunnerError> {
            unreachable!()
        }
        fn cancel(&self, _: &str) -> Result<CancelOutcome, RunnerError> {
            unreachable!()
        }
    }
    let (f, svc, path) = fixture();
    let store = crate::threads::ThreadStore::open(&f.base).unwrap();
    let runner = Arc::new(Runner(Mutex::new(0)));
    let sessions = Arc::new(SessionService::new(store, runner.clone()));
    let service = Arc::new(svc);
    service.start_cleanup(&f.base, &sessions, false).unwrap();
    assert!(!sessions.has_live_or_unknown_delegates());
    assert!(
        std::thread::spawn(move || {
            let _guard = runner.0.lock().unwrap();
            panic!("simulate failed runner update");
        })
        .join()
        .is_err()
    );
    assert_eq!(sessions.active_delegate_count(), None);
    assert_eq!(prune(&service, false).skipped_active, 1);
    assert!(path.join("README.md").is_file());
}

#[test]
fn dangling_claim_fails_closed_and_missing_descendants_resolve() {
    let (f, _, path) = fixture();
    let alias = f.base.join("alias");
    let _redirect = RedirectGuard::new(alias.clone(), &path);
    assert_eq!(
        key(&alias.join("future/deep")),
        key(&path.join("future/deep"))
    );
    assert!(overlaps(&path, alias.join("future/deep").to_str().unwrap()));
    assert!(!overlaps(&path, f.outside.join("future").to_str().unwrap()));
    let dangling = f.base.join("dangling");
    let _broken = RedirectGuard::new(dangling.clone(), &f.base.join("missing"));
    assert!(key(&dangling).is_none());
    assert!(overlaps(&path, dangling.join("future").to_str().unwrap()));
}

#[test]
fn cleanup_requires_checkout_to_point_back_to_exact_registration() {
    let (f, svc, path) = fixture();
    fs::write(
        path.join(".git"),
        format!("gitdir: {}\n", f.repo.join(".git").display()),
    )
    .unwrap();
    assert!(svc.remove("wt_gc", false).is_err());
    assert!(svc.remove("wt_gc", true).is_err());
    assert!(prune(&svc, true).candidates.is_empty());
    assert_eq!(prune(&svc, false).removed_count, 0);
    assert!(path.join("README.md").is_file());
    fs::write(
        path.join(".git"),
        "gitdir: ../../repo/.git/worktrees/wt_gc\n",
    )
    .unwrap();
    assert_eq!(prune(&svc, false).removed_count, 1);
}

#[test]
fn registration_rejects_unc_and_redirected_gitdir() {
    let (f, svc, path) = fixture();
    let admin = svc.project_paths()[0].join(".git/worktrees/wt_gc");
    verify_registration(&path, &admin).unwrap();
    NONLOCAL_VOLUME.set(true);
    let blocked = verify_registration(&path, &admin);
    NONLOCAL_VOLUME.set(false);
    assert!(matches!(blocked, Err(WorktreeError::Conflict(_))));
    fs::write(path.join(".git"), "gitdir: //example.invalid/share/admin\n").unwrap();
    assert!(matches!(
        verify_registration(&path, &admin),
        Err(WorktreeError::Conflict(_))
    ));
    let alias = f.base.join("alias");
    let _link = RedirectGuard::new(alias.clone(), &admin);
    fs::write(path.join(".git"), format!("gitdir: {}\n", alias.display())).unwrap();
    assert!(verify_registration(&path, &admin).is_err());
    assert!(path.join("README.md").is_file());
}

#[test]
fn paused_git_operations_block_prune_and_forced_removal() {
    for marker in ["rebase-merge", "MERGE_HEAD"] {
        let (f, svc, path) = fixture();
        let state = f.repo.join(".git/worktrees/wt_gc").join(marker);
        if marker == "rebase-merge" {
            fs::create_dir(&state).unwrap();
        } else {
            fs::write(&state, run_test_git(&f.repo, &["rev-parse", "HEAD"])).unwrap();
        }
        assert!(prune(&svc, true).candidates.is_empty());
        assert_eq!(prune(&svc, false).removed_count, 0);
        assert!(matches!(
            svc.remove("wt_gc", true),
            Err(WorktreeError::Conflict(_))
        ));
        assert!(state.exists() && path.join("README.md").exists());
    }
}

#[test]
fn shared_state_secondary_rejects_manual_removal_even_with_force() {
    let (f, svc, path) = fixture();
    let svc = Arc::new(svc);
    let sessions = Arc::new(SessionService::without_runner(
        crate::threads::ThreadStore::open(&f.base).unwrap(),
    ));
    svc.start_cleanup(&f.base, &sessions, true).unwrap();
    for force in [false, true] {
        assert!(matches!(
            svc.remove("wt_gc", force),
            Err(WorktreeError::Conflict(_))
        ));
    }
    assert!(path.join("README.md").exists());
    assert!(!f.repo.join(".git/worktrees/wt_gc").join(RECORD).exists());
}

#[test]
fn recovery_discovers_registration_after_hidden_directory_is_gone() {
    let (f, svc, _) = fixture();
    let hidden = interrupt(&svc);
    fs::remove_dir_all(&hidden).unwrap();
    let fresh = WorktreeService::new(&f.worktree_root, &f.repo).unwrap();
    let admin = f.repo.join(".git/worktrees/wt_gc");
    let lease = GLOBAL_COORDINATOR.acquire_lease(&hidden);
    assert_eq!(prune(&fresh, false).skipped_active, 1);
    drop(lease);
    assert_eq!(
        prune(&fresh, true).candidates,
        [hidden.file_name().unwrap().to_str().unwrap()]
    );
    assert!(admin.join(RECORD).is_file());
    assert_eq!(prune(&fresh, false).removed_count, 1);
    assert!(!admin.exists());
    assert!(!run_test_git(&f.repo, &["worktree", "list"]).contains("wt_gc"));
}

#[test]
fn recovery_never_adopts_new_or_changed_admin_metadata() {
    for removed in [false, true] {
        let (f, svc, _) = fixture();
        let hidden = interrupt(&svc);
        let admin = f.repo.join(".git/worktrees/wt_gc");
        if removed {
            fs::remove_dir_all(&hidden).unwrap();
        }
        let changed = admin.join(if removed { "private" } else { "HEAD" });
        fs::write(&changed, b"changed").unwrap();
        assert!(prune(&svc, true).candidates.is_empty());
        assert_eq!(prune(&svc, false).removed_count, 0);
        assert_eq!(fs::read(changed).unwrap(), b"changed");
        assert!(admin.join(RECORD).is_file());
        assert_eq!(hidden.join("README.md").exists(), !removed);
    }
}

#[test]
fn recovery_skips_unrelated_corrupt_records_and_honors_hidden_lease() {
    let (f, svc, _) = fixture();
    let registrations = f.repo.join(".git").join("worktrees");
    let bad = registrations.join("aaa");
    let redirected = registrations.join("aab");
    fs::create_dir(&bad).unwrap();
    fs::create_dir(&redirected).unwrap();
    fs::write(bad.join(RECORD), "{").unwrap();
    let _redirect = RedirectGuard::new(redirected.join(RECORD), &f.outside);
    let hidden = interrupt(&svc);
    let lease = GLOBAL_COORDINATOR.acquire_lease(&hidden);
    assert_eq!(prune(&svc, false).skipped_active, 1);
    assert!(hidden.join("README.md").is_file());
    drop(lease);
    assert_eq!(prune(&svc, false).removed_count, 1);
    assert_eq!(fs::read(bad.join(RECORD)).unwrap(), b"{");
}

#[test]
fn recovery_accepts_relative_admin_pointer_and_partial_deletion() {
    let (f, svc, _) = fixture();
    fs::write(
        f.repo.join(".git/worktrees/wt_gc/gitdir"),
        "../../../../wt-root/wt_gc/.git\n",
    )
    .unwrap();
    let hidden = interrupt(&svc);
    fs::remove_file(hidden.join("README.md")).unwrap();
    assert_eq!(prune(&svc, false).removed_count, 1);
    assert!(!hidden.exists());
}

#[test]
fn recovery_preserves_all_files_on_added_or_changed_content_even_after_grace() {
    for name in ["private", "README.md"] {
        let (_f, svc, _) = fixture();
        let hidden = interrupt(&svc);
        fs::write(hidden.join(name), b"new content\n").unwrap();
        assert!(prune(&svc, true).candidates.is_empty());
        assert_eq!(prune(&svc, false).removed_count, 0);
        assert_eq!(fs::read(hidden.join(name)).unwrap(), b"new content\n");
        assert!(hidden.join(".git").is_file());
    }
}

#[test]
fn swapped_target_cannot_be_quarantined() {
    let (f, svc, _) = fixture();
    let target = svc.worktree_root().join("wt_gc");
    let identity = Directory::capture(&target).unwrap();
    let admin =
        resolve_registered_worktree_git_dir(&svc.project_paths()[0], &target, svc.git_timeout())
            .unwrap();
    let contents = inventory(&target).unwrap();
    fs::rename(&target, f.outside.join("original")).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), "replacement").unwrap();
    assert!(
        quarantine(
            svc.worktree_root(),
            &target,
            "wt_gc",
            Some((admin, contents)),
            &identity
        )
        .is_err()
    );
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"replacement");
}

#[cfg(windows)]
#[test]
fn cleanup_handles_readonly_regular_files() {
    let (_f, svc, path) = fixture();
    let file = path.join("README.md");
    let mut perms = fs::metadata(&file).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&file, perms).unwrap();
    assert_eq!(prune(&svc, false).removed_count, 1);
    assert!(!path.exists());
}

#[test]
fn removal_probes_never_fetch_missing_objects() {
    let cmd = removal_command(Path::new("admin"), Path::new("checkout"));
    let env = cmd.get_envs().collect::<std::collections::HashMap<_, _>>();
    for (key, value) in [("GIT_NO_LAZY_FETCH", "1"), ("GIT_ALLOW_PROTOCOL", "")] {
        assert_eq!(
            env[std::ffi::OsStr::new(key)],
            Some(std::ffi::OsStr::new(value))
        );
    }
}

#[test]
fn competing_rename_is_denied_or_rolled_back_without_deleting_replacement() {
    let (f, svc, target) = fixture();
    let away = f.outside.join("moved");
    SWAP_AT_RENAME.set(Some(away.clone()));
    let result = prune(&svc, false);
    assert!(SWAP_AT_RENAME.take().is_none(), "did not reach the rename");
    #[cfg(windows)]
    {
        assert_eq!(result.removed_count, 1);
        assert!(!away.exists() && !target.exists());
    }
    #[cfg(unix)]
    {
        assert_eq!(result.removed_count, 0);
        assert!(away.join("README.md").exists());
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"replacement");
    }
}

#[test]
fn manual_removal_rejects_dangling_admin_markers() {
    let (f, svc, target) = fixture();
    let admin = f.repo.join(".git").join("worktrees").join("wt_gc");
    for marker in [
        "modules",
        "locked",
        "index.lock",
        "rebase-merge",
        "MERGE_HEAD",
    ] {
        let _link = RedirectGuard::new(admin.join(marker), &f.base.join("missing"));
        assert!(
            matches!(check_admin_markers(&admin), Err(WorktreeError::Conflict(_))),
            "{marker}"
        );
        // Git itself can reject an unreadable lock during ownership resolution.
        assert!(svc.remove("wt_gc", true).is_err(), "{marker}");
        assert!(target.join("README.md").is_file());
    }
}

#[test]
fn replacement_checkout_blocks_recovery_and_unregistration() {
    let (f, svc, original) = fixture();
    let hidden = interrupt(&svc);
    fs::create_dir(&original).unwrap();
    fs::copy(hidden.join(".git"), original.join(".git")).unwrap();
    fs::copy(hidden.join("README.md"), original.join("README.md")).unwrap();
    let record = Record::read(&f.repo.join(".git/worktrees/wt_gc")).unwrap();
    assert!(resume_quarantine(svc.worktree_root(), &record).is_err());
    assert!(original.join("README.md").is_file());
    assert!(hidden.join("README.md").is_file());
    assert!(run_test_git(&f.repo, &["worktree", "list"]).contains("wt_gc"));
}

#[cfg(windows)]
#[test]
fn cleanup_preserves_file_held_for_writing() {
    let (_f, svc, original) = fixture();
    let path = original.join("README.md");
    let _writer = fs::File::options().write(true).open(&path).unwrap();
    assert_eq!(prune(&svc, false).removed_count, 0);
    let hidden = fs::read_dir(svc.worktree_root())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(hidden.join("README.md").is_file());
}

#[test]
fn pending_continued_handover_excludes_worktree_from_idle_cleanup() {
    let (f, svc, path) = fixture();
    let store = crate::threads::ThreadStore::open(&f.base).unwrap();
    let now = chrono::Utc::now();
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some("parent".into()),
                title: "Parent".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    store
        .create_delegate(
            crate::threads::NewDelegate {
                id: Some("del-handover".into()),
                parent_thread_id: "parent".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                worktree: Some(path.to_string_lossy().into_owned()),
            },
            now,
        )
        .unwrap();
    let view = fw_contract::work::DelegateCheckpoint {
        relaunched_as: Some("del-next".into()),
        checkpoint_sequence: Some(1),
        ..Default::default()
    };
    store
        .transition_with_checkpoint(
            "del-handover",
            crate::threads::DelegateState::Continued,
            Some("CONTINUE".into()),
            Some(view),
            now,
        )
        .unwrap();
    let _handover_lock =
        crate::storage::lock(&store.delegate_handover_path("del-handover").unwrap())
            .unwrap()
            .unwrap();
    let sessions = Arc::new(SessionService::without_runner(store));
    let service = Arc::new(svc);
    service.start_cleanup(&f.base, &sessions, false).unwrap();
    assert_eq!(prune(&service, false).skipped_active, 1);
    assert!(path.exists());
}

fn multi_repo_fixture(prefix: &str) -> (TempGitFixture, PathBuf, WorktreeService) {
    let f = TempGitFixture::new(prefix);
    let repo_b = f.base.join("repo-b");
    fs::create_dir_all(&repo_b).unwrap();
    run_test_git(&repo_b, &["init", "-b", "main"]);
    run_test_git(&repo_b, &["config", "user.email", "test@example.com"]);
    run_test_git(&repo_b, &["config", "user.name", "Test User"]);
    fs::write(repo_b.join("README.md"), "repo b\n").unwrap();
    run_test_git(&repo_b, &["add", "README.md"]);
    run_test_git(&repo_b, &["commit", "-m", "initial commit"]);
    for repo in [&f.repo, &repo_b] {
        run_test_git(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }
    let svc = WorktreeService::with_allowed_repos(
        &f.worktree_root,
        vec![f.repo.clone(), repo_b.clone()],
        Some(f.repo.clone()),
    )
    .unwrap();
    (f, repo_b, svc)
}

fn age_all_repos(s: &WorktreeService) {
    age(s.worktree_root());
    for repo in s.project_paths() {
        let admin = repo.join(".git/worktrees");
        if admin.exists() {
            age(&admin);
        }
    }
}

#[test]
fn batch_prune_hoists_registry_reads_across_repos_and_preserves_decisions() {
    let (f, repo_b, svc) = multi_repo_fixture("fw-cleanup-batch-hoist");
    let wt_a1 = svc.create("wt_a1", "feat/a1", None, Some(&f.repo)).unwrap();
    let wt_a2 = svc.create("wt_a2", "feat/a2", None, Some(&f.repo)).unwrap();
    let wt_b1 = svc.create("wt_b1", "feat/b1", None, Some(&repo_b)).unwrap();
    let wt_b2 = svc.create("wt_b2", "feat/b2", None, Some(&repo_b)).unwrap();
    let wt_b3 = svc.create("wt_b3", "feat/b3", None, Some(&repo_b)).unwrap();
    fs::write(Path::new(&wt_a2.path).join("dirty.txt"), "dirty").unwrap();
    run_test_git(Path::new(&wt_b2.path), &["commit", "--allow-empty", "-m", "unpushed"]);
    let (orphan_empty, orphan_dirty) = (f.worktree_root.join("orphan_empty"), f.worktree_root.join("orphan_dirty"));
    fs::create_dir(&orphan_empty).unwrap();
    fs::create_dir(&orphan_dirty).unwrap();
    fs::write(orphan_dirty.join("keep.txt"), "keep").unwrap();
    let _hold = GLOBAL_COORDINATOR.reserve(Path::new(&wt_b3.path), ReservationKind::Delegate);

    for dry_run in [true, false] {
        age_all_repos(&svc);
        WORKTREE_LIST_LAUNCHES.with(|c| c.set(0));
        let out = svc.prune(Request { dry_run, min_idle_secs: Some(60) }).unwrap();
        assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 2);
        assert_eq!(out.candidates, ["orphan_empty", "wt_a1", "wt_b1"]);
        assert_eq!(
            (out.removed_count, out.skipped_dirty, out.skipped_unpushed, out.skipped_active),
            (if dry_run { 0 } else { 3 }, 2, 1, 1)
        );
    }
    assert!(!Path::new(&wt_a1.path).exists() && !Path::new(&wt_b1.path).exists() && !orphan_empty.exists());
    assert!(Path::new(&wt_a2.path).exists() && Path::new(&wt_b2.path).exists() && Path::new(&wt_b3.path).exists());
    assert!(orphan_dirty.join("keep.txt").is_file());
}

#[test]
fn batch_registry_cache_invalidates_on_concurrent_external_create_and_remove() {
    struct HookReset;
    impl Drop for HookReset {
        fn drop(&mut self) {
            AFTER_PRUNE_CANDIDATE_HOOK.with(|slot| *slot.borrow_mut() = None);
        }
    }
    let (f, repo_b, svc) = multi_repo_fixture("fw-cleanup-batch-invalidation");
    for (id, br, repo) in [
        ("wt_1", "feat/1", &f.repo),
        ("wt_2", "feat/2", &repo_b),
        ("wt_3", "feat/3", &f.repo),
        ("wt_4", "feat/4", &repo_b),
    ] {
        svc.create(id, br, None, Some(repo)).unwrap();
    }
    age_all_repos(&svc);

    let (svc_hook, repo_b_hook, _reset) = (svc.clone(), repo_b.clone(), HookReset);
    AFTER_PRUNE_CANDIDATE_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |id: &str| {
            let (svc_bg, repo_bg) = (svc_hook.clone(), repo_b_hook.clone());
            if id == "wt_1" {
                std::thread::spawn(move || svc_bg.create("wt_ext", "feat/ext", None, Some(&repo_bg)).unwrap())
                    .join().unwrap();
            } else if id == "wt_2" {
                std::thread::spawn(move || svc_bg.remove("wt_ext", true).unwrap()).join().unwrap();
            }
        }));
    });

    WORKTREE_LIST_LAUNCHES.with(|c| c.set(0));
    let summary = svc.prune(Request { dry_run: false, min_idle_secs: Some(60) }).unwrap();
    // 2 initial + 2 after external create + 2 after external remove; wt_4 reuses wt_3's warm cache.
    assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 6);
    assert_eq!(summary.removed_count, 4);
    for id in ["wt_1", "wt_2", "wt_3", "wt_4"] {
        assert!(!f.worktree_root.join(id).exists(), "{id} should be pruned");
    }

    // Direct ownership reload + in-flight mutation check.
    let mut cache = BatchRegistryCache::default();
    let target_key = key(&f.worktree_root.join("wt_new")).unwrap();
    WORKTREE_LIST_LAUNCHES.with(|c| c.set(0));
    assert_eq!(cache.owner_for(&svc, &target_key).unwrap(), None);
    assert_eq!(cache.owner_for(&svc, &target_key).unwrap(), None);
    assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 2);

    let (svc_bg, repo_bg) = (svc.clone(), repo_b.clone());
    std::thread::spawn(move || svc_bg.create("wt_new", "feat/new", None, Some(&repo_bg)).unwrap())
        .join().unwrap();
    let canonical_repo_b = fs::canonicalize(&repo_b).unwrap();
    assert_eq!(cache.owner_for(&svc, &target_key).unwrap(), Some(canonical_repo_b.clone()));
    assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 4);

    let in_flight = diff::DiffCacheMutation::begin(&svc.diff_cache);
    assert_eq!(cache.owner_for(&svc, &target_key).unwrap(), Some(canonical_repo_b));
    assert!(cache.snapshot.is_none());
    assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 6);
    drop(in_flight);

    let svc_bg = svc.clone();
    std::thread::spawn(move || svc_bg.remove("wt_new", true).unwrap()).join().unwrap();
    assert_eq!(cache.owner_for(&svc, &target_key).unwrap(), None);
    assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 8);
}
