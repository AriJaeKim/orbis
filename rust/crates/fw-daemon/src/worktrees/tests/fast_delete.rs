//! Fast worktree deletion, graveyard recovery, DiffCache ordering, and 2-slot CARGO_TARGET_DIR pool tests.

use super::{TempGitFixture, run_test_git};
use crate::runner::SessionService;
use crate::storage::tests::RedirectGuard;
use crate::worktrees::cleanup::{
    GRAVEYARD_WORKERS, QUARANTINE_PREFIX, QuarantineGuard, Request as PruneRequest,
    graveyard_worker_count, wait_for_graveyard_idle,
};
use crate::worktrees::lifecycle::{
    CARGO_TARGET_POOL_SLOTS, CargoTargetPool, Directory, GRAVEYARD_DIR, RECORD, Record,
    drain_graveyard_ticket, inventory, remove_tree, remove_worktree_with_options,
};
use crate::worktrees::service::WorktreeService;
use crate::worktrees::{
    BEFORE_DIFF_PHASE_HOOK, WORKTREE_LIST_LAUNCHES, WorktreeError,
};
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[test]
fn destructive_walk_rechecks_replaced_files_and_directories() {
    for directory in [false, true] {
        let fixture = TempGitFixture::new("fw-replaced-child");
        let root = fs::canonicalize(&fixture.worktree_root).unwrap();
        let target = root.join("tree");
        fs::create_dir(&target).unwrap();
        let child = target.join("child");
        let create = || {
            if directory {
                fs::create_dir(&child).unwrap();
            } else {
                fs::write(&child, b"same bytes").unwrap();
            }
        };
        create();
        let contents = inventory(&target).unwrap();
        let identity = Directory::capture(&target).unwrap().identity();
        fs::rename(&child, root.join("old")).unwrap();
        create();
        assert!(remove_tree(&root, &target, identity, Some(&contents)).is_err());
        assert!(child.exists());
    }
}

fn populate_synthetic_files(root: &std::path::Path, dirs: usize, files_per_dir: usize) {
    let base = root.join("rust").join("target").join("debug").join("deps");
    let mut last_path = None;
    for d in 0..dirs {
        let sub = base.join(format!("shard_{d:02}"));
        fs::create_dir_all(&sub).unwrap();
        for f in 0..files_per_dir {
            let p = sub.join(format!("obj_{f:03}.rlib"));
            fs::write(&p, b"synthetic-artifact").unwrap();
            last_path = Some(p);
        }
    }
    // Commit the test fixture's own 5,000-file creation batch to the filesystem journal before
    // timing `remove()`, so the benchmark measures removal latency rather than flushing setup writes.
    if let Some(p) = last_path
        && let Ok(f) = fs::OpenOptions::new().write(true).open(p)
    {
        let _ = f.sync_all();
    }
}

fn warm_worktree_admin_cache(repo: &std::path::Path, worktree_id: &str) {
    // Warm OS/AV file cache on Git's freshly-written admin files (just like a real worktree
    // that has been used/inspected before teardown) so cold Defender scans on temp files
    // created milliseconds ago by `git worktree add` do not skew the removal benchmark.
    let admin = repo.join(".git").join("worktrees").join(worktree_id);
    let mut stack = vec![admin];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let _ = fs::read(&p);
                }
            }
        }
    }
}

#[test]
fn fast_remove_5000_file_worktree_returns_before_tree_delete_and_graveyard_drains() {
    let fix = TempGitFixture::new("fw-wt-fast-5k");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    assert_eq!(graveyard_worker_count(), GRAVEYARD_WORKERS);
    assert_eq!(GRAVEYARD_WORKERS, 4);

    // Quarantine removal must return without deleting the tree. A synchronous delete of these
    // 5,000 files takes about 650ms on Windows. The rename, admin hash and two synced ticket
    // writes take 16-25ms there in debug and release builds.
    const REMOVE_BUDGET_MS: u64 = 50;
    let budget = Duration::from_millis(REMOVE_BUDGET_MS);
    // Allow up to 3 trials to tolerate transient OS scheduler preemption during parallel test runs.
    let mut best = Duration::MAX;
    for attempt in 0..3 {
        let id = format!("wt_5k_{attempt}");
        let branch = format!("feat/fast-5k-{attempt}");
        let info = service.create(&id, &branch, Some("main"), None).unwrap();
        let wt_path = PathBuf::from(&info.path);
        populate_synthetic_files(&wt_path, 50, 100);
        warm_worktree_admin_cache(&fix.repo, &id);
        let _ = fs::read(wt_path.join(".git"));

        let started = Instant::now();
        let removed = service.remove(&id, true).unwrap();
        let elapsed = started.elapsed();
        assert!(removed.removed);
        assert!(!wt_path.exists(), "worktree path must disappear immediately");
        let admin = fix.repo.join(".git").join("worktrees").join(&id);
        assert!(
            !admin.exists(),
            "admin registration must be synchronously removed BEFORE remove() returns"
        );
        best = best.min(elapsed);

        // Immediately recreate the SAME worktree_id on the SAME branch while graveyard drains!
        let recreated = service.checkout_branch(&id, &branch, None, None).unwrap();
        assert!(PathBuf::from(&recreated.path).is_dir());
        assert!(admin.is_dir());

        // Background 4-worker graveyard drains the old hidden tree without touching recreated wt.
        assert!(
            wait_for_graveyard_idle(Duration::from_secs(30)),
            "graveyard did not drain within 30s"
        );
        assert!(PathBuf::from(&recreated.path).is_dir());
        assert!(admin.is_dir());
        assert!(service.remove(&id, true).unwrap().removed);
        assert!(wait_for_graveyard_idle(Duration::from_secs(30)));
        assert!(!admin.exists(), "admin registration must be deleted");
        let leftovers: Vec<_> = fs::read_dir(&fix.worktree_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            leftovers.is_empty(),
            "quarantine directory should be fully drained, leftovers: {leftovers:?}"
        );
        if best < budget {
            break;
        }
    }
    assert!(
        best < budget,
        "expected removal of a 5,000-file tree within {budget:?}, best elapsed was {best:?}"
    );
}

#[test]
fn graveyard_aborts_fail_closed_on_deep_nested_reparse_in_large_tree() {
    let fix = TempGitFixture::new("fw-wt-large-reparse");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_big_rep", "feat/big-rep", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    populate_synthetic_files(&wt_path, 4, 100);
    let sentinel = fix.outside.join("outside_keep.txt");
    fs::write(&sentinel, "do not delete").unwrap();
    let deep = wt_path
        .join("rust")
        .join("target")
        .join("debug")
        .join("deps")
        .join("shard_00");
    let _link = RedirectGuard::new(deep.join("escape_link"), &fix.outside);

    // On large forced removals (>16 entries), either rejected synchronously OR quarantined and
    // drained cleanly by unlinking ONLY the nested junction/symlink without following its target
    // and without leaving stuck `.orbis-gc-deleting-*` directories or tickets on disk.
    match service.remove("wt_big_rep", true) {
        Err(WorktreeError::ForbiddenPath(_)) => {
            assert!(wt_path.is_dir(), "rejected worktree must remain intact");
        }
        Ok(res) => {
            assert!(res.removed);
            assert!(wait_for_graveyard_idle(Duration::from_secs(30)));
            let stuck_quarantine = fs::read_dir(&fix.worktree_root)
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| e.file_name().to_string_lossy().starts_with(QUARANTINE_PREFIX));
            assert!(
                !stuck_quarantine,
                "graveyard must unlink nested reparse safely without leaving stuck quarantine dir"
            );
            let tickets = fs::read_dir(fix.repo.join(".git").join(GRAVEYARD_DIR))
                .unwrap()
                .filter_map(|e| e.ok())
                .count();
            assert_eq!(tickets, 0, "graveyard ticket must be cleaned after drain");
            assert!(!fix.repo.join(".git").join("worktrees").join("wt_big_rep").exists());
        }
        Err(other) => panic!("unexpected error on nested reparse in large tree: {other:?}"),
    }
    assert!(fix.outside.is_dir(), "reparse target directory must remain intact");
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "do not delete");
}

#[test]
fn ignored_untracked_check_uses_directory_flag_without_descending_into_huge_target() {
    let fix = TempGitFixture::new("fw-wt-ignored-dir");
    fs::create_dir_all(fix.repo.join("rust")).unwrap();
    fs::write(fix.repo.join("rust/Cargo.toml"), "[workspace]\n").unwrap();
    fs::write(fix.repo.join(".gitignore"), "rust/target/\n").unwrap();
    run_test_git(&fix.repo, &["add", ".gitignore", "rust/Cargo.toml"]);
    run_test_git(&fix.repo, &["commit", "-m", "ignore rust/target"]);

    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_big_ign", "feat/big-ign", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    // 5,000 ignored files inside rust/target/: without `--directory` this would exceed
    // MAX_IGNORED_INVENTORY_BYTES or scan thousands of entries; with `--directory` it reports 1 dir.
    populate_synthetic_files(&wt_path, 50, 100);

    let err = service.remove("wt_big_ign", false).unwrap_err();
    assert!(
        matches!(err, WorktreeError::IgnoredUntrackedFiles { count: 1 }),
        "expected IgnoredUntrackedFiles {{ count: 1 }} via --directory, got {err:?}"
    );
    assert!(wt_path.exists());

    // Force removal still works cleanly and drains in the background.
    assert!(service.remove("wt_big_ign", true).unwrap().removed);
    assert!(!wt_path.exists());
    assert!(wait_for_graveyard_idle(Duration::from_secs(30)));
}

#[test]
fn diff_cache_hit_avoids_git_worktree_list_and_invalidates_on_ref_move() {
    let fix = TempGitFixture::new("fw-wt-diff-cache-order");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_fast_diff", "feat/fast-diff", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    fs::write(wt_path.join("README.md"), "hello world\ncached line\n").unwrap();

    // First call is a cache miss and launches `git worktree list`.
    WORKTREE_LIST_LAUNCHES.with(|c| c.set(0));
    let first = service.diff("wt_fast_diff", None).unwrap();
    assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 1);
    assert!(first.diff.contains("+cached line"));

    // Second call hits DiffCache BEFORE `git worktree list` — zero git subprocesses!
    WORKTREE_LIST_LAUNCHES.with(|c| c.set(0));
    BEFORE_DIFF_PHASE_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|| panic!("cache hit launched git diff")));
    });
    let second = service.diff("wt_fast_diff", None).unwrap();
    BEFORE_DIFF_PHASE_HOOK.with(|slot| slot.borrow_mut().take());
    assert_eq!(
        WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get),
        0,
        "DiffCache hit must check cache before spawning git worktree list"
    );
    assert_eq!(second, first);

    // Moving the checked-out branch externally invalidates the cache on next diff.
    fs::write(fix.repo.join("README.md"), "updated upstream\n").unwrap();
    run_test_git(&fix.repo, &["add", "README.md"]);
    run_test_git(&fix.repo, &["commit", "-m", "advance base"]);
    run_test_git(
        &fix.repo,
        &["update-ref", "refs/heads/feat/fast-diff", "HEAD"],
    );
    let refreshed = service.diff("wt_fast_diff", None).unwrap();
    assert!(
        refreshed.status.starts_with("M"),
        "expected staged/index status delta after external ref move, got: {:?}",
        refreshed.status
    );
}

#[test]
fn graveyard_crash_recovery_on_startup_drains_and_verifies_admin_blake3() {
    let fix = TempGitFixture::new("fw-wt-graveyard-recover");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    service
        .create("wt_crash", "feat/crash", Some("main"), None)
        .unwrap();
    let original = fs::canonicalize(fix.worktree_root.join("wt_crash")).unwrap();
    let admin = fs::canonicalize(fix.repo.join(".git/worktrees/wt_crash")).unwrap();
    let hidden = fs::canonicalize(&fix.worktree_root)
        .unwrap()
        .join(format!("{QUARANTINE_PREFIX}crash-sim"));
    let dir_id = Directory::capture(&original).unwrap();
    Record::write(&admin, &original, &hidden, &dir_id, None).unwrap();
    fs::rename(&original, &hidden).unwrap();

    // Tampering with `.git/worktrees/wt_crash` must fail full-BLAKE3 verification.
    let orig_head = fs::read(admin.join("HEAD")).unwrap();
    fs::write(admin.join("HEAD"), b"tampered\n").unwrap();
    let record = Record::read(&admin).unwrap();
    assert!(record.preflight().is_err());
    fs::write(admin.join("HEAD"), orig_head).unwrap();

    // Fresh service startup (`start_cleanup`) recovers the interrupted graveyard record.
    let fresh = Arc::new(WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap());
    let store = crate::threads::ThreadStore::open(&fix.base).unwrap();
    let sessions = Arc::new(SessionService::without_runner(store));
    fresh.start_cleanup(&fix.base, &sessions, false).unwrap();

    assert!(wait_for_graveyard_idle(Duration::from_secs(30)));
    assert!(!hidden.exists(), "startup recovery must drain hidden dir");
    assert!(!admin.exists(), "startup recovery must remove admin dir");
    assert!(!admin.join(RECORD).exists());
}

#[test]
fn pinned_removal_preserves_nested_reparse_rejection_fail_closed() {
    let fix = TempGitFixture::new("fw-wt-pinned-reparse");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_rep", "feat/rep", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    let sentinel = fix.outside.join("sentinel.txt");
    fs::write(&sentinel, "untouched").unwrap();
    let sub = wt_path.join("deep").join("dir");
    fs::create_dir_all(&sub).unwrap();
    let _link = RedirectGuard::new(sub.join("escape"), &fix.outside);

    let err = remove_worktree_with_options(&fix.repo, &fix.worktree_root, "wt_rep", true)
        .unwrap_err();
    assert!(matches!(err, WorktreeError::ForbiddenPath(_)));
    assert!(sentinel.is_file());
    assert!(wt_path.is_dir());
}

#[test]
fn cargo_target_pool_leases_two_slots_reuses_artifacts_and_reclaims_stale() {
    let fix = TempGitFixture::new("fw-wt-cargo-pool");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();

    // Internal checkout_branch callers (e.g. refill) must NOT consume a pool slot.
    service
        .checkout_branch("wt_refill_only", "feat/refill-only", Some("main"), None)
        .unwrap();
    assert!(
        service.cargo_target_dir("wt_refill_only").is_none(),
        "checkout_branch must not leak CargoTargetPool slots"
    );

    // First two WorktreeService::create calls acquire slot-0 and slot-1 automatically.
    let wt1 = service
        .create("wt_slot1", "feat/slot1", Some("main"), None)
        .unwrap();
    let wt2 = service
        .create("wt_slot2", "feat/slot2", Some("main"), None)
        .unwrap();
    let dir1 = service
        .cargo_target_dir("wt_slot1")
        .expect("wt_slot1 must lease slot-0");
    let dir2 = service
        .cargo_target_dir("wt_slot2")
        .expect("wt_slot2 must lease slot-1");
    assert_ne!(dir1, dir2);
    assert!(dir1.ends_with("slot-0"));
    assert!(dir2.ends_with("slot-1"));
    assert_eq!(CARGO_TARGET_POOL_SLOTS, 2);

    // Plant a warm build artifact inside slot-0 to prove release keeps cache warm.
    let warm = dir1.join("warm_dep.rmeta");
    fs::write(&warm, b"cached-build").unwrap();

    // Third concurrent worktree gracefully gets None (both slots occupied).
    let _wt3 = service
        .create("wt_slot3", "feat/slot3", Some("main"), None)
        .unwrap();
    assert!(service.cargo_target_dir("wt_slot3").is_none());

    // Removing wt_slot1 releases slot-0 while keeping warm artifacts intact.
    service.remove("wt_slot1", true).unwrap();
    assert!(service.cargo_target_dir("wt_slot1").is_none());
    assert!(warm.is_file(), "released slot must keep warm Cargo artifacts");

    // Re-acquiring for wt_slot3 claims freed slot-0; idempotent re-acquire returns same slot.
    let pool = CargoTargetPool::for_worktree_root(&fix.worktree_root).unwrap();
    let wt3_path = fs::canonicalize(fix.worktree_root.join("wt_slot3")).unwrap();
    let leased = pool.acquire("wt_slot3", &wt3_path).unwrap().unwrap();
    assert_eq!(leased.slot, 0);
    assert_eq!(leased.target_dir, dir1);
    let again = pool.acquire("wt_slot3", &wt3_path).unwrap().unwrap();
    assert_eq!(again, leased);

    // Stale lease reclamation frees a slot whose worktree directory vanished.
    let wt2_path = PathBuf::from(&wt2.path);
    fs::remove_dir_all(&wt2_path).unwrap();
    assert_eq!(pool.reclaim_stale().unwrap(), 1);
    assert!(service.cargo_target_dir("wt_slot2").is_none());

    let _ = wt1;
    assert!(wait_for_graveyard_idle(Duration::from_secs(30)));
}

#[test]
fn non_force_remove_keeps_cargo_slot_on_failure_and_preserves_dirty_subdir() {
    let fix = TempGitFixture::new("fw-wt-nonforce-slot");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_dirty", "feat/dirty", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    let slot = service
        .cargo_target_dir("wt_dirty")
        .expect("wt_dirty should lease a cargo slot");

    let sub = wt_path.join("nested").join("dir");
    fs::create_dir_all(&sub).unwrap();
    let uncommitted = sub.join("wip.rs");
    fs::write(&uncommitted, "fn wip() {}\n").unwrap();

    // Non-force removal must fail with Conflict and MUST NOT release the live worktree's slot.
    let err = service.remove("wt_dirty", false).unwrap_err();
    assert!(matches!(err, WorktreeError::Conflict(_)));
    assert_eq!(fs::read_to_string(&uncommitted).unwrap(), "fn wip() {}\n");
    assert_eq!(service.cargo_target_dir("wt_dirty"), Some(slot));

    // Stale reclamation must NOT evict a live worktree's slot.
    let pool = CargoTargetPool::for_worktree_root(&fix.worktree_root).unwrap();
    assert_eq!(pool.reclaim_stale().unwrap(), 0);
    assert!(service.cargo_target_dir("wt_dirty").is_some());
}

#[test]
fn case_insensitive_admin_marker_rejected_and_per_worktree_ref_cached() {
    let fix = TempGitFixture::new("fw-wt-markers-refs");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_marker", "feat/marker", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    let admin = fix.repo.join(".git").join("worktrees").join("wt_marker");

    // Mixed/upper-case admin marker must be rejected fail-closed even on force removal.
    let marker = admin.join("LOCKED");
    fs::write(&marker, "held\n").unwrap();
    let err = service.remove("wt_marker", true).unwrap_err();
    assert!(matches!(err, WorktreeError::Conflict(_)));
    assert!(wt_path.is_dir());
    fs::remove_file(&marker).unwrap();

    // Per-worktree ref namespace (`refs/worktree/*`) resolves from git_dir (not common_dir).
    let head_sha = info.head_sha;
    let wt_ref_dir = admin.join("refs").join("worktree");
    fs::create_dir_all(&wt_ref_dir).unwrap();
    fs::write(wt_ref_dir.join("local-head"), format!("{head_sha}\n")).unwrap();
    fs::write(admin.join("HEAD"), "ref: refs/worktree/local-head\n").unwrap();

    WORKTREE_LIST_LAUNCHES.with(|c| c.set(0));
    let first = service.diff("wt_marker", None).unwrap();
    assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 1);

    WORKTREE_LIST_LAUNCHES.with(|c| c.set(0));
    let second = service.diff("wt_marker", None).unwrap();
    assert_eq!(WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get), 0);
    assert_eq!(first, second);

    assert!(service.remove("wt_marker", true).unwrap().removed);
    assert!(wait_for_graveyard_idle(Duration::from_secs(30)));
}

#[test]
fn multi_repo_fast_remove_verifies_backlink_before_selecting_repo() {
    let fix_a = TempGitFixture::new("fw-wt-multi-a");
    let fix_b = TempGitFixture::new("fw-wt-multi-b");
    let root = fix_b.worktree_root.clone();
    let service = WorktreeService::with_allowed_repos(
        &root,
        vec![fix_a.repo.clone(), fix_b.repo.clone()],
        Some(fix_b.repo.clone()),
    )
    .unwrap();
    let info = service
        .create("wt_shared", "feat/shared", Some("main"), None)
        .unwrap();
    assert!(PathBuf::from(&info.path).is_dir());

    // Plant a decoy `.git/worktrees/wt_shared/gitdir` inside repo A pointing elsewhere.
    let decoy = fix_a.repo.join(".git").join("worktrees").join("wt_shared");
    fs::create_dir_all(&decoy).unwrap();
    fs::write(decoy.join("gitdir"), fix_a.outside.join(".git").to_string_lossy().as_bytes())
        .unwrap();

    // remove() must verify backlink, skip repo A's decoy, and cleanly remove repo B's worktree.
    assert!(service.remove("wt_shared", true).unwrap().removed);
    assert!(!PathBuf::from(&info.path).exists());
    assert!(!fix_b.repo.join(".git/worktrees/wt_shared").exists());
    assert!(decoy.is_dir(), "decoy in unrelated repo A must remain untouched");
    assert!(wait_for_graveyard_idle(Duration::from_secs(30)));
}

#[test]
fn prune_retries_graveyard_ticket_and_recovers_partial_admin_unlink() {
    let fix = TempGitFixture::new("fw-wt-prune-ticket");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    service.create("wt_retry", "feat/retry", Some("main"), None).unwrap();
    let root = fs::canonicalize(&fix.worktree_root).unwrap();
    let original = fs::canonicalize(root.join("wt_retry")).unwrap();
    let admin = fs::canonicalize(fix.repo.join(".git/worktrees/wt_retry")).unwrap();
    let qname = format!("{QUARANTINE_PREFIX}retry-0001");
    let hidden = root.join(&qname);
    let dir_id = Directory::capture(&original).unwrap();
    let record = Record::write(&admin, &original, &hidden, &dir_id, None).unwrap();
    fs::remove_file(admin.join(RECORD)).unwrap();
    let graveyard = fix.repo.join(".git").join(GRAVEYARD_DIR);
    fs::create_dir_all(&graveyard).unwrap();
    let ticket = graveyard.join(format!("{qname}.json"));
    fs::write(&ticket, serde_json::to_vec(&record).unwrap()).unwrap();

    // Holding QuarantineGuard before rename_to_hidden must prevent recover_graveyard from deleting ticket.
    let guard = QuarantineGuard::acquire(&hidden).expect("acquire in-flight guard");
    assert_eq!(service.recover_graveyard().unwrap(), 0);
    assert!(ticket.is_file(), "in-flight ticket must not be deleted while guard is held");
    drop(guard);

    // Simulate quarantine rename followed by partial admin unlink (`gitdir` already unlinked).
    fs::rename(&original, &hidden).unwrap();
    fs::remove_file(admin.join("gitdir")).unwrap();

    // Tampering with admin must fail closed BEFORE deleting `hidden`.
    let extra = admin.join("injected.txt");
    fs::write(&extra, b"bad").unwrap();
    assert!(drain_graveyard_ticket(&root, &record, &ticket, false).is_err());
    assert!(hidden.exists(), "failed admin validation must not delete hidden quarantine");
    assert!(extra.is_file());
    fs::remove_file(&extra).unwrap();

    // Periodic prune discovers `.git/orbis-graveyard/*.json`, previews on dry_run, and drains subset admin.
    let dry = serde_json::to_value(
        service.prune(PruneRequest { dry_run: true, min_idle_secs: Some(60) }).unwrap(),
    ).unwrap();
    let candidates = dry["candidates"].as_array().unwrap();
    assert!(candidates.iter().any(|v| v.as_str() == Some(qname.as_str())), "dry_run must list graveyard ticket: {dry}");
    let ran = serde_json::to_value(
        service.prune(PruneRequest { dry_run: false, min_idle_secs: Some(60) }).unwrap(),
    ).unwrap();
    assert_eq!(ran["removed_count"].as_u64(), Some(1));
    assert!(!hidden.exists());
    assert!(!admin.exists());
    assert!(!ticket.exists());
}

#[test]
fn prune_retries_failed_graveyard_drain_without_touching_recreated_worktree() {
    retry_recreated_worktree(false, false, true);
}

#[test]
fn prune_skips_completed_admin_unlink_even_if_registration_identity_is_reused() {
    retry_recreated_worktree(true, true, true);
}

#[test]
fn prune_preserves_parked_registration_with_legacy_ticket_and_reused_inode() {
    retry_recreated_worktree(false, true, true);
    retry_recreated_worktree(false, true, false);
}

fn retry_recreated_worktree(admin_removed: bool, parked: bool, locked: bool) {
    let fix = TempGitFixture::new("fw-wt-prune-recreated");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    service.create("wt_reuse", "feat/reuse", Some("main"), None).unwrap();
    let root = fs::canonicalize(&fix.worktree_root).unwrap();
    let original = fs::canonicalize(root.join("wt_reuse")).unwrap();
    let admin = fs::canonicalize(fix.repo.join(".git/worktrees/wt_reuse")).unwrap();
    let qname = format!("{QUARANTINE_PREFIX}retry-0002");
    let hidden = root.join(&qname);
    let dir_id = Directory::capture(&original).unwrap();
    let record = Record::write(&admin, &original, &hidden, &dir_id, None).unwrap();
    fs::remove_file(admin.join(RECORD)).unwrap();
    let graveyard = fix.repo.join(".git").join(GRAVEYARD_DIR);
    fs::create_dir_all(&graveyard).unwrap();
    let ticket = graveyard.join(format!("{qname}.json"));
    fs::write(&ticket, serde_json::to_vec(&record).unwrap()).unwrap();

    // Simulate synchronous quarantine + admin removal, then immediate same-id recreation while drain failed.
    fs::rename(&original, &hidden).unwrap();
    fs::remove_dir_all(&admin).unwrap();
    let recreated = service.checkout_branch("wt_reuse", "feat/reuse", None, None).unwrap();
    assert!(PathBuf::from(&recreated.path).is_dir());

    // Force inode reuse on every filesystem, including Windows. Older tickets lack the flag.
    let mut json = serde_json::to_value(&record).unwrap();
    json["admin_identity"] = serde_json::to_value(Directory::capture(&admin).unwrap().identity()).unwrap();
    assert!(json.get("admin_removed").is_none());
    if admin_removed {
        json["admin_removed"] = true.into();
    }
    if parked {
        fs::rename(&original, root.join("parked")).unwrap();
    }
    if locked {
        fs::write(admin.join("locked"), b"new registration").unwrap();
    } else {
        // Simulate reuse of every file identity, so even full inventory equality cannot help.
        json["admin_contents"] = serde_json::to_value(inventory(&admin).unwrap()).unwrap();
    }
    let before = inventory(&admin).unwrap();
    fs::write(&ticket, serde_json::to_vec(&json).unwrap()).unwrap();
    let ran = serde_json::to_value(
        service.prune(PruneRequest { dry_run: false, min_idle_secs: Some(60) }).unwrap(),
    ).unwrap();
    assert_eq!(ran["removed_count"].as_u64(), Some(1));
    assert!(!hidden.exists(), "prune must retry and drain failed graveyard checkout");
    assert!(!ticket.exists(), "prune must remove drained ticket");
    assert_eq!(inventory(&admin).unwrap(), before);
    assert!(admin.join("gitdir").is_file());
    if parked {
        fs::rename(root.join("parked"), &original).unwrap();
    }
    assert!(PathBuf::from(&recreated.path).is_dir(), "recreated worktree must remain intact");
}
