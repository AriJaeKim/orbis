#[test]
fn phase2_worktree_helpers_match_git_oracle_with_zero_spawns() {
    use crate::worktrees::{
        WorktreeError,
        git::{check_removal_index, collect_filter_drivers_in_context, is_worktree_clean_or_git},
    };
    let f = TempGitFixture::new("gix-p2-helpers");
    let wt = f.worktree_root.join("wt_p2");
    git(&f.repo, &["remote", "add", "origin", f.repo.to_str().unwrap()]);
    git(&f.repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&f.repo, &["config", "branch.main.remote", "origin"]);
    git(&f.repo, &["config", "branch.main.merge", "refs/heads/main"]);
    git(&f.repo, &["config", "status.showUntrackedFiles", "no"]);
    git(&f.repo, &["worktree", "add", "-b", "topic", wt.to_str().unwrap()]);
    let admin = crate::worktrees::validate_workspace_git_dir(&wt, Duration::from_secs(5))
        .unwrap()
        .unwrap();

    // 1. Clean linked worktree: filter check, index check, clean check, pushed check = 0 spawns.
    let mut drivers = BTreeSet::new();
    super::super::GIT_SPAWNS.with(|n| n.set(0));
    collect_filter_drivers_in_context(&wt, Some(&admin), &mut drivers, Duration::from_secs(5)).unwrap();
    assert!(drivers.is_empty());
    let probe_err = || WorktreeError::LimitExceeded("removal probe incomplete".into());
    check_removal_index(&admin, &wt, &drivers, Duration::from_secs(5)).unwrap();
    assert!(
        is_worktree_clean_or_git(&admin, &wt, &drivers, Duration::from_secs(5), probe_err).unwrap()
    );
    let reader = Repository::from_git_dir_with_worktree_all_untracked(&admin, &wt).unwrap();
    assert_eq!(reader.is_head_pushed(deadline()), Some(true));
    assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 0);

    // 2. Racily-clean same-content rewrite stays clean with 0 spawns.
    fs::write(wt.join("README.md"), "hello world\n").unwrap();
    super::super::GIT_SPAWNS.with(|n| n.set(0));
    assert!(
        is_worktree_clean_or_git(&admin, &wt, &drivers, Duration::from_secs(5), probe_err).unwrap()
    );
    assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 0);

    // 3. Nested untracked file is still caught despite status.showUntrackedFiles=no.
    fs::create_dir(wt.join("nested")).unwrap();
    fs::write(wt.join("nested/new.txt"), "new\n").unwrap();
    super::super::GIT_SPAWNS.with(|n| n.set(0));
    assert!(
        !is_worktree_clean_or_git(&admin, &wt, &drivers, Duration::from_secs(5), probe_err)
            .unwrap()
    );
    assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 0);
    fs::remove_dir_all(wt.join("nested")).unwrap();

    // 4. Dirty tracked edit reports dirty with 0 spawns.
    fs::write(wt.join("README.md"), "dirty edit\n").unwrap();
    super::super::GIT_SPAWNS.with(|n| n.set(0));
    assert!(
        !is_worktree_clean_or_git(&admin, &wt, &drivers, Duration::from_secs(5), probe_err)
            .unwrap()
    );
    assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 0);
    fs::write(wt.join("README.md"), "hello world\n").unwrap();

    // 5. Unpushed commit on tracked branch and detached HEAD match git oracle.
    git(&wt, &["branch", "--set-upstream-to=origin/main"]);
    git(&wt, &["commit", "--allow-empty", "-m", "ahead"]);
    let reader = Repository::from_git_dir_with_worktree(&admin, &wt).unwrap();
    assert_eq!(reader.is_head_pushed(deadline()), Some(false));
    git(&f.repo, &["update-ref", "refs/remotes/origin/other", &head(&wt)]);
    assert_eq!(reader.is_head_pushed(deadline()), Some(false));
    git(&f.repo, &["update-ref", "refs/remotes/origin/main", &head(&wt)]);
    assert_eq!(reader.is_head_pushed(deadline()), Some(true));
    git(&wt, &["checkout", "--detach"]);
    let detached = Repository::from_git_dir_with_worktree(&admin, &wt).unwrap();
    assert_eq!(detached.is_head_pushed(deadline()), Some(true));
    git(&wt, &["commit", "--allow-empty", "-m", "detached unpushed"]);
    assert_eq!(
        Repository::from_git_dir_with_worktree(&admin, &wt)
            .unwrap()
            .is_head_pushed(deadline()),
        Some(false)
    );
}

#[test]
fn phase2_worktree_helpers_fall_back_on_filters_extensions_reftable_and_redirects() {
    use crate::worktrees::{
        WorktreeError,
        git::{check_removal_index, collect_filter_drivers_in_context, is_worktree_clean_or_git},
    };
    let check_fallback = |label: &str, f: &TempGitFixture| {
        let mut drivers = BTreeSet::new();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let _ = collect_filter_drivers_in_context(&f.repo, None, &mut drivers, Duration::from_secs(5));
        assert!(
            super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0,
            "{label}: filter check must fall back to git"
        );
    };

    // Uppercase [FILTER "evil"] section must fall back and be detected.
    {
        let f = TempGitFixture::new("gix-p2-upper-filter");
        let cfg = f.repo.join(".git/config");
        fs::write(&cfg, format!("{}\n[FILTER \"evil\"]\n\tclean = cat\n", fs::read_to_string(&cfg).unwrap())).unwrap();
        let mut drivers = BTreeSet::new();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        collect_filter_drivers_in_context(&f.repo, None, &mut drivers, Duration::from_secs(5)).unwrap();
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
        assert!(drivers.contains("evil"));
    }

    // Empty [filter ""] must fall back and be rejected.
    {
        let f = TempGitFixture::new("gix-p2-empty-filter");
        let cfg = f.repo.join(".git/config");
        fs::write(&cfg, format!("{}\n[filter \"\"]\n\tclean = cat\n", fs::read_to_string(&cfg).unwrap())).unwrap();
        let mut drivers = BTreeSet::new();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        assert!(collect_filter_drivers_in_context(&f.repo, None, &mut drivers, Duration::from_secs(5)).is_err());
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
    }

    // include.path, extensions.worktreeConfig, and reftable dir all fall back.
    {
        let f = TempGitFixture::new("gix-p2-include");
        git(&f.repo, &["config", "include.path", "extra.cfg"]);
        check_fallback("include.path", &f);
    }
    {
        let f = TempGitFixture::new("gix-p2-wtcfg");
        git(&f.repo, &["config", "extensions.worktreeConfig", "true"]);
        check_fallback("worktreeConfig", &f);
    }
    {
        let f = TempGitFixture::new("gix-p2-reftable");
        fs::create_dir_all(f.repo.join(".git/reftable")).unwrap();
        check_fallback("reftable", &f);
    }

    // Symlink/reparse redirect on worktree root is rejected cleanly.
    {
        let f = TempGitFixture::new("gix-p2-redirect");
        let alias = f.base.join("alias");
        let _guard = crate::storage::tests::RedirectGuard::new(alias.clone(), &f.repo);
        assert!(Repository::open(&alias).is_none());
        assert!(crate::worktrees::validate_workspace_git_dir(&alias, Duration::from_secs(5)).is_err());
    }

    // Shallow clone falls back on is_head_pushed; unsafe index flags fail closed.
    {
        let f = TempGitFixture::new("gix-p2-shallow-index");
        git(&f.repo, &["commit", "--allow-empty", "-m", "second"]);
        git(&f.repo, &["clone", "--no-local", "--depth=1", ".", "../shallow"]);
        let shallow = f.base.join("shallow");
        assert_eq!(Repository::open(&shallow).unwrap().is_head_pushed(deadline()), None);

        let admin = f.repo.join(".git");
        let empty = BTreeSet::new();
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            git(&f.repo, &["update-index", flag, "README.md"]);
            assert!(check_removal_index(&admin, &f.repo, &empty, Duration::from_secs(5)).is_err());
            git(&f.repo, &["update-index", "--no-assume-unchanged", "--no-skip-worktree", "README.md"]);
        }
        fs::write(f.repo.join("ita.txt"), "intent\n").unwrap();
        git(&f.repo, &["add", "-N", "ita.txt"]);
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        assert!(
            !is_worktree_clean_or_git(&admin, &f.repo, &empty, Duration::from_secs(5), || {
                WorktreeError::LimitExceeded("removal probe incomplete".into())
            })
            .unwrap()
        );
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
    }

    // Manual removal preserves Conflict (not LimitExceeded) when fallback git status truncates.
    {
        let f = TempGitFixture::new("gix-p2-manual-conflict");
        git(&f.repo, &["config", "filter.noop.clean", "cat"]);
        let svc = WorktreeService::new(&f.worktree_root, &f.repo).unwrap();
        svc.create("wt_trunc", "feat/trunc", None, None).unwrap();
        let wt = f.worktree_root.join("wt_trunc");
        let pad = "a".repeat(90);
        for idx in 0..160 {
            fs::write(wt.join(format!("untracked_trunc_{idx:04}_{pad}.txt")), "x").unwrap();
        }
        let err = svc.remove("wt_trunc", false).unwrap_err();
        assert!(
            matches!(&err, WorktreeError::Conflict(msg) if msg == "dirty or unreadable worktree"),
            "expected Conflict on truncated fallback status probe, got {err:?}"
        );
        let admin = crate::worktrees::validate_workspace_git_dir(&wt, Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let mut drivers = BTreeSet::new();
        drivers.insert("noop".to_owned());
        assert!(matches!(
            is_worktree_clean_or_git(&admin, &wt, &drivers, Duration::from_secs(5), || {
                WorktreeError::LimitExceeded("removal probe incomplete".into())
            }),
            Err(WorktreeError::LimitExceeded(_))
        ));
    }
}
