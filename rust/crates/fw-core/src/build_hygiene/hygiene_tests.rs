use super::*;

struct TempPool {
    root: PathBuf,
    cfg: Config,
}

impl TempPool {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "orbis-hygiene-fix-{:016x}",
            getrandom::u64().unwrap()
        ));
        let pool = root.join("pool");
        fs::create_dir_all(&pool).unwrap();
        Self {
            root,
            cfg: Config {
                enabled: true,
                roots: vec![pool],
                worktree_min_age_minutes: 0,
                target_min_age_minutes: 0,
                low_disk_target_min_age_minutes: 0,
                ..Default::default()
            },
        }
    }

    fn git_project(&self, name: &str, extra_target_files: usize) -> PathBuf {
        let project = self.cfg.roots[0].join(name);
        let target = project.join("rust/target");
        fs::create_dir_all(target.join("debug")).unwrap();
        run_git(&project, &["init", "-b", "main"]);
        fs::write(project.join(".gitignore"), "/rust/target/\n").unwrap();
        fs::write(target.with_file_name("Cargo.toml"), "").unwrap();
        fs::write(target.join("debug/.cargo-lock"), "").unwrap();
        for i in 0..extra_target_files {
            fs::write(target.join(format!("debug/out-{i}")), "artifact").unwrap();
        }
        target
    }

    fn linked_checkout(&self, name: &str, extra_files: usize) -> PathBuf {
        let repo = self.root.join(format!("repo-{name}"));
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("source"), "original").unwrap();
        for i in 0..extra_files {
            fs::write(repo.join(format!("f-{i:03}.txt")), "payload").unwrap();
        }
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "base"]);
        run_git(&repo, &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
        let path = self.cfg.roots[0].join(name);
        run_git(
            &repo,
            &["worktree", "add", "-b", name, path.to_str().unwrap()],
        );
        path
    }
}

impl Drop for TempPool {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_git(dir: &Path, args: &[&str]) {
    let mut cmd = crate::child_env::command("git", crate::child_env::Child::Tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let result = cmd
        .stdin(std::process::Stdio::null())
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn oversized_target_is_skipped_without_zeroing_shared_budget() {
    let f = TempPool::new();
    // 25 entries total in aaa-big: initial inspect fits in max_entries=65 (leaving ~35),
    // but 25*2 = 50 >= remaining (~35), so aaa-big must be skipped WITHOUT zeroing budget.
    let big = f.git_project("aaa-big", 22);
    // Small target in zzz-small (~4 entries, needs <= 12 total) must still be cleaned!
    let small = f.git_project("zzz-small", 1);
    let limits = SweepLimits {
        max_entries: 65,
        max_duration: Duration::from_secs(15),
        ..Default::default()
    };
    let report = sweep_with_options(
        &f.cfg,
        Scope::Targets,
        false,
        &BTreeMap::new(),
        limits,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    assert!(!report.budget_exhausted, "{report:?}");
    assert!(big.exists(), "oversized target should be skipped intact");
    assert!(!small.exists(), "smaller subsequent target should be cleaned");
    assert_eq!(report.removed_targets, std::slice::from_ref(&small));
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.path == big && s.reason.contains("exceeds remaining sweep budget")),
        "{report:?}"
    );
}

#[test]
fn per_root_child_cursor_advances_past_exhausting_first_child() {
    let f = TempPool::new();
    // aaa-huge has enough entries to exhaust max_entries=20 during inspect.
    let huge = f.git_project("aaa-huge", 30);
    // zzz-small fits inside max_entries=20.
    let small = f.git_project("zzz-small", 1);
    let limits = SweepLimits {
        max_entries: 20,
        max_duration: Duration::from_secs(15),
        ..Default::default()
    };
    let first = sweep_with_options(
        &f.cfg,
        Scope::Targets,
        false,
        &BTreeMap::new(),
        limits,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    let root_key = f.cfg.roots[0].to_string_lossy().into_owned();
    assert!(first.budget_exhausted, "{first:?}");
    assert_eq!(first.child_cursors.get(&root_key).map(String::as_str), Some("aaa-huge"));
    assert!(huge.exists() && small.exists());

    let second = sweep_with_options(
        &f.cfg,
        Scope::Targets,
        false,
        &first.child_cursors,
        limits,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    assert!(!second.budget_exhausted, "{second:?}");
    assert!(second.child_cursors.is_empty(), "{second:?}");
    assert!(huge.exists());
    assert!(!small.exists());
    assert_eq!(second.removed_targets, std::slice::from_ref(&small));
}

#[test]
fn worktree_removal_requires_time_reserve_and_finishes_under_dedicated_limit() {
    // Part A: when remaining time is below the worktree removal reserve, do not start removal.
    let f_reserve = TempPool::new();
    let wt_a = f_reserve.linked_checkout("topic-a", 2);
    let tight = SweepLimits {
        max_entries: 50_000,
        max_duration: Duration::from_secs(5),
        worktree_remove_reserve: Duration::from_secs(15),
        worktree_remove_limit: Duration::from_secs(30),
    };
    let skipped = sweep_with_options(
        &f_reserve.cfg,
        Scope::Worktrees,
        false,
        &BTreeMap::new(),
        tight,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    assert!(skipped.budget_exhausted, "{skipped:?}");
    assert!(skipped.removed_worktrees.is_empty() && skipped.partially_removed.is_empty());
    assert!(wt_a.exists() && wt_a.join("source").exists());
    assert!(
        skipped
            .skipped
            .iter()
            .any(|s| s.reason.contains("insufficient sweep time remaining")),
        "{skipped:?}"
    );

    // Part B: once removal starts with remaining >= reserve, an approaching shared
    // deadline must NOT kill `git worktree remove` mid-flight.
    let f_finish = TempPool::new();
    let wt_b = f_finish.linked_checkout("topic-b", 120);
    let budget = Budget {
        left: Cell::new(50_000),
        deadline: Instant::now() + Duration::from_secs(5),
        worktree_remove_reserve: Duration::from_millis(100),
        worktree_remove_limit: Duration::from_secs(30),
        stopped: &|| false,
    };
    let mut report = BuildHygieneReport::default();
    worktrees::clean_old_worktrees_with(&wt_b, 0, &[], &budget, &mut report, |cmd, deadline, limit| {
        // Delay only after admission, so even a fast Git runs past the shared deadline.
        assert!(deadline > budget.deadline);
        assert_eq!(limit, budget.worktree_remove_limit);
        std::thread::sleep(budget.remaining());
        assert!(budget.exhausted());
        worktrees::capture(cmd, deadline, limit)
    })
    .unwrap();
    assert_eq!(report.removed_worktrees, std::slice::from_ref(&wt_b));
    assert!(report.partially_removed.is_empty(), "{report:?}");
    assert!(!wt_b.exists(), "checkout should be completely removed");
}

#[test]
fn empty_orbis_retirement_dirs_are_cleaned_while_nonempty_markerless_dirs_survive() {
    let f = TempPool::new();
    let target = f.git_project("project", 0);
    let empty_retired = sibling(&target, "retiring").unwrap();
    fs::rename(&target, &empty_retired).unwrap();
    // Simulate interruption right after deleting the last Cargo marker file,
    // leaving only nested empty subdirectories.
    fs::remove_file(empty_retired.join("debug/.cargo-lock")).unwrap();
    fs::create_dir_all(empty_retired.join("debug/deps/nested")).unwrap();

    // Preview detects the empty retirement shell.
    let preview = sweep(
        &f.cfg,
        Scope::Targets,
        true,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    assert_eq!(
        preview.candidates,
        std::slice::from_ref(&empty_retired),
        "{preview:?}"
    );
    assert!(empty_retired.exists());

    // Apply cleanly removes it.
    let applied = sweep(
        &f.cfg,
        Scope::Targets,
        false,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    assert_eq!(
        applied.removed_targets,
        std::slice::from_ref(&empty_retired),
        "{applied:?}"
    );
    assert!(!empty_retired.exists());

    // A retirement dir with even a 0-byte regular file and no Cargo marker must still survive.
    let with_file = sibling(&target, "retiring").unwrap();
    fs::create_dir_all(with_file.join("debug")).unwrap();
    fs::write(with_file.join("debug/zero.bin"), b"").unwrap();
    // A plain empty `target` dir without a Cargo marker must also survive.
    fs::create_dir_all(target.join("debug")).unwrap();

    let guarded = sweep(
        &f.cfg,
        Scope::Targets,
        false,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    assert!(guarded.removed_targets.is_empty(), "{guarded:?}");
    assert!(with_file.join("debug/zero.bin").is_file());
    assert!(target.join("debug").is_dir());
    assert!(
        guarded
            .skipped
            .iter()
            .any(|s| s.path == with_file && s.reason == "unrecognized Cargo output"),
        "{guarded:?}"
    );
    assert!(
        guarded
            .skipped
            .iter()
            .any(|s| s.path == target && s.reason == "unrecognized Cargo output"),
        "{guarded:?}"
    );
}

#[test]
fn scope_all_advances_past_first_worktree_deferred_on_fresh_budget() {
    let f = TempPool::new();
    let first = f.linked_checkout("aaa-wt", 1);
    let second = f.linked_checkout("bbb-wt", 1);
    let key = f.cfg.roots[0].to_string_lossy().into_owned();
    let sweep = |cursors: &BTreeMap<String, String>, limits| {
        sweep_with_options(
            &f.cfg,
            Scope::All,
            false,
            cursors,
            limits,
            |_| Some(100 * GIB),
            || false,
            |_| Some(()),
        )
        .unwrap()
    };
    let deferred = sweep(
        &BTreeMap::new(),
        SweepLimits {
            max_duration: Duration::from_secs(10),
            worktree_remove_reserve: Duration::from_secs(15),
            ..Default::default()
        },
    );
    assert!(deferred.budget_exhausted && first.exists() && second.exists());
    assert_eq!(deferred.child_cursors[&key], "aaa-wt");
    let resumed = sweep(&deferred.child_cursors, SweepLimits::default());
    assert_eq!(resumed.removed_worktrees, [second]);
    assert!(first.exists() && resumed.child_cursors.is_empty());
}

#[test]
fn scope_all_worktree_reserve_skip_records_resume_at_cursor_and_resumes_at_child() {
    let f = TempPool::new();
    // aaa-target is a plain repo (not a linked worktree) whose target gets cleaned first.
    let target_a = f.git_project("aaa-target", 1);
    // bbb-wt and ccc-wt are eligible linked worktrees; ccc-wt also has a Cargo target.
    let wt_b = f.linked_checkout("bbb-wt", 1);
    let wt_c = f.linked_checkout("ccc-wt", 1);
    let root_key = f.cfg.roots[0].to_string_lossy().into_owned();

    // First Scope::All sweep has enough time for target cleanup, but less than
    // worktree_remove_reserve so bbb-wt's worktree removal is deferred.
    let tight = SweepLimits {
        max_entries: 50_000,
        max_duration: Duration::from_secs(5),
        worktree_remove_reserve: Duration::from_secs(15),
        worktree_remove_limit: Duration::from_secs(30),
    };
    let first = sweep_with_options(
        &f.cfg,
        Scope::All,
        false,
        &BTreeMap::new(),
        tight,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    assert!(first.budget_exhausted, "{first:?}");
    assert!(!target_a.exists(), "aaa-target should have been cleaned");
    assert!(wt_b.exists() && wt_c.exists(), "worktrees must not be removed under reserve");
    assert!(first.removed_worktrees.is_empty(), "{first:?}");
    assert!(first.completed_roots.is_empty(), "{first:?}");
    assert_eq!(
        first.child_cursors.get(&root_key).map(String::as_str),
        Some("/bbb-wt"),
        "must record first reserve-skipped child as resume-at cursor: {first:?}"
    );
    assert!(
        first
            .skipped
            .iter()
            .any(|s| s.path == wt_b && s.reason == worktrees::INSUFFICIENT_WORKTREE_RESERVE),
        "{first:?}"
    );

    // Next Scope::All sweep with ample reserve resumes AT bbb-wt (not past it!)
    // and removes both bbb-wt and ccc-wt, clearing the cursor.
    let ample = SweepLimits {
        max_entries: 50_000,
        max_duration: Duration::from_secs(30),
        worktree_remove_reserve: Duration::from_secs(1),
        worktree_remove_limit: Duration::from_secs(30),
    };
    let second = sweep_with_options(
        &f.cfg,
        Scope::All,
        false,
        &first.child_cursors,
        ample,
        |_| Some(100 * GIB),
        || false,
        |_| Some(()),
    )
    .unwrap();
    assert!(!second.budget_exhausted, "{second:?}");
    assert!(second.child_cursors.is_empty(), "{second:?}");
    assert_eq!(second.completed_roots, f.cfg.roots);
    assert!(!wt_b.exists(), "bbb-wt must be removed on resume");
    assert!(!wt_c.exists(), "ccc-wt must be removed on resume");
    assert_eq!(second.removed_worktrees, vec![wt_b, wt_c]);
}
