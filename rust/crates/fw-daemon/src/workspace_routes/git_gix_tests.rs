fn git_fallback_json(dir: &Path, protected: bool) -> Value {
    let mut roots = WorkspaceRoots::new();
    if protected {
        roots.add_protected_dir("private vault");
    }
    roots.insert("demo", dir.to_path_buf());
    let canon = fs::canonicalize(dir).unwrap();
    let git_dir = crate::worktrees::validate_workspace_git_dir(&canon, GIT_COMMAND_TIMEOUT)
        .unwrap()
        .unwrap();
    let unavailable = || error(503, "unavailable");
    let resp = workspace_git_fallback(&git_dir, &canon, &roots, "demo", &unavailable);
    assert_eq!(resp.status, 200);
    serde_json::from_slice(&resp.body).unwrap()
}

#[test]
fn git_route_gix_matches_git_oracle_with_zero_spawns() {
    let base = make_temp_dir("git-gix-oracle");
    let dir = base.join("repo");
    fs::create_dir_all(&dir).unwrap();
    init_git(&dir);

    // 1. Unborn branch: matches fallback with 0 spawns.
    super::super::CONTEXT_GIT_SPAWNS.with(|n| n.set(0));
    crate::worktrees::GIT_SPAWNS.with(|n| n.set(0));
    let unborn_resp = git_raw_response(&dir);
    assert_eq!(super::super::CONTEXT_GIT_SPAWNS.with(std::cell::Cell::get), 0);
    assert_eq!(crate::worktrees::GIT_SPAWNS.with(std::cell::Cell::get), 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&unborn_resp.body).unwrap(),
        git_fallback_json(&dir, false)
    );

    // 2. Clean repo with multi-file commit, empty commit, and merge commit.
    fs::write(dir.join("README.md"), "# Hello\n").unwrap();
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    assert!(run_git(&dir, &["add", "."]).status.success());
    assert!(run_git(&dir, &["commit", "-m", "initial commit"]).status.success());
    assert!(run_git(&dir, &["commit", "--allow-empty", "-m", "empty commit"]).status.success());
    assert!(run_git(&dir, &["checkout", "-b", "side"]).status.success());
    fs::write(dir.join("side.txt"), "side\n").unwrap();
    assert!(run_git(&dir, &["add", "side.txt"]).status.success());
    assert!(run_git(&dir, &["commit", "-m", "side commit"]).status.success());
    assert!(run_git(&dir, &["checkout", "main"]).status.success());
    fs::write(dir.join("main.txt"), "main\n").unwrap();
    assert!(run_git(&dir, &["add", "main.txt"]).status.success());
    assert!(run_git(&dir, &["commit", "-m", "main commit"]).status.success());
    assert!(run_git(&dir, &["merge", "--no-ff", "side", "-m", "merge side"]).status.success());
    assert!(run_git(&dir, &["config", "status.showUntrackedFiles", "no"]).status.success());

    // Upstream divergence: ahead 1, behind 1.
    let main_sha = String::from_utf8_lossy(&run_git(&dir, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned();
    let parent_sha = String::from_utf8_lossy(&run_git(&dir, &["rev-parse", "HEAD~1"]).stdout)
        .trim()
        .to_owned();
    assert!(run_git(&dir, &["remote", "add", "origin", dir.to_str().unwrap()]).status.success());
    assert!(run_git(&dir, &["checkout", "-b", "upstream_tip", &parent_sha]).status.success());
    assert!(run_git(&dir, &["commit", "--allow-empty", "-m", "remote only"]).status.success());
    let remote_sha = String::from_utf8_lossy(&run_git(&dir, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_owned();
    assert!(run_git(&dir, &["checkout", "main"]).status.success());
    assert!(run_git(&dir, &["update-ref", "refs/remotes/origin/main", &remote_sha]).status.success());
    assert!(run_git(&dir, &["branch", "--set-upstream-to=origin/main"]).status.success());
    assert_eq!(
        String::from_utf8_lossy(&run_git(&dir, &["rev-parse", "HEAD"]).stdout).trim(),
        main_sha
    );

    // Dirty tracked + nested untracked + protected files.
    fs::write(dir.join("README.md"), "# Edited\n").unwrap();
    fs::create_dir_all(dir.join("nested/Private Vault")).unwrap();
    fs::write(dir.join("nested/new.txt"), "visible\n").unwrap();
    fs::write(dir.join("nested/Private Vault/secret.txt"), "hidden\n").unwrap();

    super::super::CONTEXT_GIT_SPAWNS.with(|n| n.set(0));
    crate::worktrees::GIT_SPAWNS.with(|n| n.set(0));
    let actual = git_response(&dir);
    assert_eq!(super::super::CONTEXT_GIT_SPAWNS.with(std::cell::Cell::get), 0);
    assert_eq!(crate::worktrees::GIT_SPAWNS.with(std::cell::Cell::get), 0);
    let expected = git_fallback_json(&dir, true);
    assert_eq!(actual, expected);
    // Merge commit + merged side commit are ahead of parent_sha by 2; remote_sha is ahead by 1.
    assert_eq!((actual["ahead"].as_u64(), actual["behind"].as_u64()), (Some(2), Some(1)));

    // 3. Detached HEAD parity with 0 spawns.
    assert!(run_git(&dir, &["checkout", "--detach"]).status.success());
    super::super::CONTEXT_GIT_SPAWNS.with(|n| n.set(0));
    crate::worktrees::GIT_SPAWNS.with(|n| n.set(0));
    let detached_resp = git_raw_response(&dir);
    assert_eq!(super::super::CONTEXT_GIT_SPAWNS.with(std::cell::Cell::get), 0);
    assert_eq!(crate::worktrees::GIT_SPAWNS.with(std::cell::Cell::get), 0);
    let detached: Value = serde_json::from_slice(&detached_resp.body).unwrap();
    assert_eq!(detached, git_fallback_json(&dir, false));
    assert_eq!(detached["branch"], "HEAD (no branch)");

    // 4. Linked worktree parity with 0 spawns.
    let wt_dir = base.join("linked-wt");
    assert!(run_git(&dir, &["worktree", "add", "-b", "topic", wt_dir.to_str().unwrap()]).status.success());
    super::super::CONTEXT_GIT_SPAWNS.with(|n| n.set(0));
    crate::worktrees::GIT_SPAWNS.with(|n| n.set(0));
    let wt_resp = git_raw_response(&wt_dir);
    assert_eq!(super::super::CONTEXT_GIT_SPAWNS.with(std::cell::Cell::get), 0);
    assert_eq!(crate::worktrees::GIT_SPAWNS.with(std::cell::Cell::get), 0);
    let wt_val: Value = serde_json::from_slice(&wt_resp.body).unwrap();
    assert_eq!(wt_val, git_fallback_json(&wt_dir, false));
    assert_eq!(wt_val["branch"], "topic");

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn git_route_falls_back_to_git_for_includes_worktree_config_and_reftable() {
    for (label, setup) in [
        ("include.path", 0u8),
        ("extensions.worktreeConfig", 1u8),
        ("reftable", 2u8),
    ] {
        let dir = make_temp_dir("git-gix-fb");
        init_git(&dir);
        fs::write(dir.join("README.md"), "hi\n").unwrap();
        assert!(run_git(&dir, &["add", "README.md"]).status.success());
        assert!(run_git(&dir, &["commit", "-m", "init"]).status.success());
        match setup {
            0 => {
                assert!(run_git(&dir, &["config", "include.path", "missing.cfg"]).status.success());
            }
            1 => {
                assert!(run_git(&dir, &["config", "extensions.worktreeConfig", "true"]).status.success());
            }
            _ => {
                fs::create_dir_all(dir.join(".git/reftable")).unwrap();
            }
        }
        super::super::CONTEXT_GIT_SPAWNS.with(|n| n.set(0));
        crate::worktrees::GIT_SPAWNS.with(|n| n.set(0));
        let resp = git_raw_response(&dir);
        assert_eq!(resp.status, 200, "{label}");
        let total_spawns = super::super::CONTEXT_GIT_SPAWNS.with(std::cell::Cell::get)
            + crate::worktrees::GIT_SPAWNS.with(std::cell::Cell::get);
        assert!(total_spawns > 0, "{label} must fall back to git");
        let _ = fs::remove_dir_all(&dir);
    }
}
