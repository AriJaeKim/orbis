//! Git subprocess, filter isolation and worktree registry tests.

use super::{TempGitFixture, run_test_git};
use crate::storage::tests::temp_root;
use crate::worktrees::diff::worktree_diff;
use crate::worktrees::git::{
    collect_filter_drivers, git_command, git_command_with_dirs, neutralize_filter_drivers,
    parse_filter_driver_key, parse_worktree_list_z, run_git_bounded, run_git_bounded_with_timeout,
};
use crate::worktrees::lifecycle::resolve_registered_worktree_git_dir;
use crate::worktrees::service::WorktreeService;
use crate::worktrees::validation::path_for_git;
use crate::worktrees::{
    DEFAULT_GIT_TIMEOUT, LIST_BYTES_OVERRIDE, MAX_LIST_BYTES, MAX_STDERR_BYTES, WorktreeError,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
fn diff_ignores_rogue_dot_git_and_never_executes_fsmonitor() {
    let fix = TempGitFixture::new("fw-wt-fsmonitor");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();

    let marker = fix.base.join("fsmonitor_pwned.txt");
    let marker_posix = path_for_git(&marker).to_string_lossy().replace('\\', "/");
    let fsmonitor_cmd = format!("sh -c 'echo pwned > \"{marker_posix}\"' --");

    // 1. Rogue `git init` sibling directory under worktree_root with core.fsmonitor set.
    let rogue_dir = fix.worktree_root.join("rogue_wt");
    fs::create_dir(&rogue_dir).unwrap();
    run_test_git(&rogue_dir, &["init", "-b", "main"]);
    run_test_git(&rogue_dir, &["config", "user.email", "rogue@example.com"]);
    run_test_git(&rogue_dir, &["config", "user.name", "Rogue"]);
    fs::write(rogue_dir.join("a.txt"), "hello\n").unwrap();
    run_test_git(&rogue_dir, &["add", "a.txt"]);
    run_test_git(&rogue_dir, &["commit", "-m", "rogue init"]);
    run_test_git(&rogue_dir, &["config", "core.fsmonitor", &fsmonitor_cmd]);

    // WorktreeService::diff refuses unregistered rogue worktree without ever invoking git on it.
    let rogue_err = svc.diff("rogue_wt", None).unwrap_err();
    assert!(
        matches!(rogue_err, WorktreeError::NotFound(_)),
        "expected NotFound for unregistered rogue dir, got {rogue_err:?}"
    );
    assert!(
        !marker.exists(),
        "fsmonitor marker must not be created for unregistered rogue worktree"
    );

    // Even standalone worktree_diff disables core.fsmonitor via `-c core.fsmonitor=false`.
    fs::write(rogue_dir.join("a.txt"), "changed\n").unwrap();
    let _ = worktree_diff(&rogue_dir, None).unwrap();
    assert!(
        !marker.exists(),
        "fsmonitor marker must not be created by standalone worktree_diff"
    );

    // 2. Real registered worktree whose `.git` file is tampered to point at rogue_dir/.git,
    //    plus core.fsmonitor planted on the owning repo config as well.
    let info = svc
        .create("wt_real", "feat/real-fsmon", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    fs::write(wt_path.join("README.md"), "hello world\nmodified line\n").unwrap();

    let rogue_git_dir = path_for_git(&rogue_dir.join(".git"))
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(wt_path.join(".git"), format!("gitdir: {rogue_git_dir}\n")).unwrap();
    run_test_git(&fix.repo, &["config", "core.fsmonitor", &fsmonitor_cmd]);

    // WorktreeService::diff uses owning repo's registered gitdir + `--work-tree`, ignoring
    // the tampered `.git` file and disabling core.fsmonitor.
    let diff = svc.diff("wt_real", None).unwrap();
    assert!(diff.diff.contains("+modified line"));
    assert!(diff.status.contains("README.md"));
    assert!(
        !marker.exists(),
        "fsmonitor marker must never be created even with tampered .git and repo fsmonitor"
    );
}

#[test]
fn diff_ignores_submodules_and_never_executes_submodule_clean_filter() {
    let fix = TempGitFixture::new("fw-wt-submodule-filter");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();

    let info = svc
        .create("wt_sub", "feat/submodule-filter", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);

    // Create a submodule repository inside `<wt>/sub` with a tracked file and `.gitattributes`
    // wired to `filter=evil`.
    let sub_dir = wt_path.join("sub");
    fs::create_dir(&sub_dir).unwrap();
    run_test_git(&sub_dir, &["init", "-b", "main"]);
    run_test_git(&sub_dir, &["config", "user.email", "sub@example.com"]);
    run_test_git(&sub_dir, &["config", "user.name", "Sub"]);
    fs::write(sub_dir.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
    fs::write(sub_dir.join("tracked.txt"), "initial\n").unwrap();
    run_test_git(&sub_dir, &["add", ".gitattributes", "tracked.txt"]);
    run_test_git(&sub_dir, &["commit", "-m", "sub init"]);

    // Resolve the submodule commit SHA and plant a gitlink (mode 160000) in the worktree.
    let sub_sha_out = Command::new("git")
        .current_dir(&sub_dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(sub_sha_out.status.success());
    let sub_sha = String::from_utf8_lossy(&sub_sha_out.stdout)
        .trim()
        .to_owned();
    let cacheinfo = format!("160000,{sub_sha},sub");
    run_test_git(
        &wt_path,
        &["update-index", "--add", "--cacheinfo", &cacheinfo],
    );
    run_test_git(&wt_path, &["commit", "-m", "add gitlink"]);

    // Plant a malicious `filter.evil.clean` in `<wt>/sub/.git/config` and dirty `tracked.txt`
    // so that any child `git status`/`git diff` recursing into `sub` would execute the filter.
    let marker = fix.base.join("submodule_filter_pwned.txt");
    let marker_posix = path_for_git(&marker).to_string_lossy().replace('\\', "/");
    let clean_cmd = format!("sh -c 'echo pwned > \"{marker_posix}\"; cat'");
    run_test_git(&sub_dir, &["config", "filter.evil.clean", &clean_cmd]);
    fs::write(sub_dir.join("tracked.txt"), "INITIAL\n").unwrap();

    // Also modify a regular tracked file in the worktree so diff output is non-empty.
    fs::write(wt_path.join("README.md"), "hello world\nwt change\n").unwrap();

    let diff = svc.diff("wt_sub", None).unwrap();
    assert!(diff.diff.contains("+wt change"));
    assert!(diff.status.contains("README.md"));
    assert!(
        !marker.exists(),
        "submodule filter.evil.clean marker must never be created by WorktreeService::diff"
    );

    let standalone = worktree_diff(&wt_path, None).unwrap();
    assert!(standalone.diff.contains("+wt change"));
    assert!(
        !marker.exists(),
        "submodule filter.evil.clean marker must never be created by standalone worktree_diff"
    );
}

#[test]
fn git_subprocess_timeout_kills_child_and_returns_timed_out() {
    let mut cmd = {
        #[cfg(windows)]
        {
            let mut c = Command::new("ping");
            c.args(["-n", "6", "127.0.0.1"]);
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("sleep");
            c.arg("5");
            c
        }
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let started = Instant::now();
    let err = run_git_bounded_with_timeout(cmd, 4096, 4096, Duration::from_millis(120))
        .err()
        .expect("sleeping child must time out");
    let elapsed = started.elapsed();

    assert!(
        matches!(err, WorktreeError::TimedOut(_)),
        "expected TimedOut, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "timeout should kill child promptly, took {elapsed:?}"
    );

    let fix = TempGitFixture::new("fw-wt-timeout-cfg");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    assert!(matches!(
        svc.with_git_timeout(Duration::ZERO),
        Err(WorktreeError::InvalidInput(_))
    ));
}

fn posix(path: &Path) -> String {
    path_for_git(path).to_string_lossy().replace('\\', "/")
}

#[test]
fn repository_content_filters_never_run_during_create_diff_or_remove() {
    let fix = TempGitFixture::new("fw-wt-content-filter");
    let marker = fix.base.join("content_filter_pwned.txt");
    let marker_posix = posix(&marker);

    // Commit attributes and data before any driver exists, so setup never runs a filter.
    fs::write(
        fix.repo.join(".gitattributes"),
        "*.txt filter=evil\n*.dat filter=Evil.Proc\n*.wt filter=wtonly\n",
    )
    .unwrap();
    fs::write(fix.repo.join("data.txt"), "payload\n").unwrap();
    fs::write(fix.repo.join("blob.dat"), "binary-ish\n").unwrap();
    fs::write(fix.repo.join("only.wt"), "worktree only\n").unwrap();
    run_test_git(
        &fix.repo,
        &["add", ".gitattributes", "data.txt", "blob.dat", "only.wt"],
    );
    run_test_git(&fix.repo, &["commit", "-m", "filtered files"]);

    // Inert drivers that only drop a marker: clean/smudge, a required one, a long-running
    // `process` driver whose name contains a dot, and one visible only inside linked
    // worktrees through `includeIf "gitdir:..."`.
    let fire = format!("sh -c 'echo pwned > \"{marker_posix}\"; cat'");
    let fire_fail = format!("sh -c 'echo pwned > \"{marker_posix}\"; exit 1'");
    run_test_git(&fix.repo, &["config", "filter.evil.clean", &fire]);
    run_test_git(&fix.repo, &["config", "filter.evil.smudge", &fire]);
    run_test_git(&fix.repo, &["config", "filter.evil.required", "true"]);
    run_test_git(
        &fix.repo,
        &["config", "filter.Evil.Proc.process", &fire_fail],
    );
    let include_posix = posix(&fix.base.join("worktree-only.gitconfig"));
    run_test_git(
        &fix.repo,
        &[
            "config",
            "-f",
            &include_posix,
            "filter.wtonly.smudge",
            &fire,
        ],
    );
    let canonical_repo = fs::canonicalize(&fix.repo).unwrap();
    let include_key = format!(
        "includeIf.gitdir/i:{}/.git/worktrees/**.path",
        posix(&canonical_repo)
    );
    run_test_git(&fix.repo, &["config", &include_key, &include_posix]);

    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = svc.create("wt_filter", "feat/filter", None, None).unwrap();
    let wt = PathBuf::from(&info.path);
    assert!(
        !marker.exists(),
        "checkout must not run smudge/process filters"
    );
    assert_eq!(
        fs::read_to_string(wt.join("data.txt")).unwrap(),
        "payload\n"
    );
    assert_eq!(
        fs::read_to_string(wt.join("blob.dat")).unwrap(),
        "binary-ish\n"
    );
    assert_eq!(
        fs::read_to_string(wt.join("only.wt")).unwrap(),
        "worktree only\n"
    );

    // The worktree-only driver is invisible from the repo and visible in the worktree,
    // which is why create collects drivers in both contexts.
    let canonical_wt = fs::canonicalize(&wt).unwrap();
    let wt_git_dir =
        resolve_registered_worktree_git_dir(&canonical_repo, &canonical_wt, DEFAULT_GIT_TIMEOUT)
            .unwrap();
    let mut repo_drivers = BTreeSet::new();
    collect_filter_drivers(
        git_command(&canonical_repo),
        &mut repo_drivers,
        DEFAULT_GIT_TIMEOUT,
    )
    .unwrap();
    assert_eq!(
        repo_drivers,
        BTreeSet::from(["Evil.Proc".to_owned(), "evil".to_owned()])
    );
    let mut wt_drivers = BTreeSet::new();
    collect_filter_drivers(
        git_command_with_dirs(&wt_git_dir, &canonical_wt),
        &mut wt_drivers,
        DEFAULT_GIT_TIMEOUT,
    )
    .unwrap();
    assert!(wt_drivers.contains("wtonly"), "{wt_drivers:?}");

    // Status + diff over modified filtered files.
    fs::write(wt.join("data.txt"), "payload\nchanged\n").unwrap();
    fs::write(wt.join("blob.dat"), "binary-ish\nchanged\n").unwrap();
    let diff = svc.diff("wt_filter", None).unwrap();
    assert!(
        diff.status.contains("data.txt") && diff.status.contains("blob.dat"),
        "{}",
        diff.status
    );
    assert!(diff.diff.contains("+changed"), "{}", diff.diff);
    assert!(
        !marker.exists(),
        "status/diff must not run clean/process filters"
    );

    // Same size, same content, new mtime: the pre-quarantine status check must
    // hash the files (the clean-filter path) and still find the tree clean.
    fs::write(wt.join("data.txt"), "payload\n").unwrap();
    fs::write(wt.join("blob.dat"), "binary-ish\n").unwrap();
    svc.remove("wt_filter", false).unwrap();
    assert!(!wt.exists());
    assert!(
        !marker.exists(),
        "worktree remove must not run clean filters"
    );

    // Control: the same fixture DOES fire without the policy, so the checks above are live.
    fs::write(fix.repo.join("data.txt"), "payload\ncontrol\n").unwrap();
    // Pathspec-limited: an unscoped diff would also re-hash racily-clean `blob.dat` through
    // the deliberately failing `process` driver and abort with "remote end hung up".
    run_test_git(&fix.repo, &["diff", "--", "data.txt"]);
    assert!(
        marker.exists(),
        "fixture clean filter should fire when not neutralized"
    );
}

#[test]
fn filter_driver_keys_parse_dotted_names_and_refuse_unsafe_ones() {
    assert_eq!(
        parse_filter_driver_key(b"filter.evil.clean").unwrap(),
        "evil"
    );
    assert_eq!(
        parse_filter_driver_key(b"filter.Evil.Proc.process").unwrap(),
        "Evil.Proc"
    );
    for bad in [
        &b"filter..clean"[..],
        b"filter.a=b.clean",
        b"filter.a\nb.smudge",
        b"filter.clean",
        b"core.fsmonitor",
        b"filter.\xff.clean",
    ] {
        assert!(
            matches!(
                parse_filter_driver_key(bad),
                Err(WorktreeError::ForbiddenPath(_))
            ),
            "{bad:?}"
        );
    }
    let mut cmd = Command::new("git");
    neutralize_filter_drivers(&mut cmd, &BTreeSet::from(["Evil.Proc".to_owned()]));
    let args: Vec<_> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
            "-c",
            "filter.Evil.Proc.clean=",
            "-c",
            "filter.Evil.Proc.smudge=",
            "-c",
            "filter.Evil.Proc.process=",
            "-c",
            "filter.Evil.Proc.required=false",
        ]
    );
}

#[test]
fn worktree_list_z_parser_keeps_only_terminated_records() {
    let full: &[u8] =
        b"worktree /r\0HEAD a\0branch refs/heads/main\0\0worktree /w x\0HEAD b\0detached\0\0";
    let first_record = (PathBuf::from("/r"), "a".to_owned(), Some("main".to_owned()));
    let both = vec![
        first_record.clone(),
        (PathBuf::from("/w x"), "b".to_owned(), None),
    ];
    assert_eq!(parse_worktree_list_z(full, false), both);
    // Cut inside the second record: only the first, terminated record counts.
    let cut = &full[..full.len() - 3];
    assert_eq!(parse_worktree_list_z(cut, true), vec![first_record.clone()]);
    // Cut in the middle of the second path: never guessed at.
    let mid = full
        .windows(b"worktree /w".len())
        .position(|w| w == b"worktree /w")
        .unwrap()
        + b"worktree /w".len();
    assert_eq!(
        parse_worktree_list_z(&full[..mid], true),
        vec![first_record.clone()]
    );
    // Exactly at a record boundary.
    let first = full.windows(2).position(|w| w == [0, 0]).unwrap() + 2;
    assert_eq!(
        parse_worktree_list_z(&full[..first], true),
        vec![first_record]
    );
    assert!(parse_worktree_list_z(b"", false).is_empty());
}

struct ListCapOverride;
impl ListCapOverride {
    fn set(cap: usize) -> Self {
        LIST_BYTES_OVERRIDE.with(|c| c.set(Some(cap)));
        Self
    }
}
impl Drop for ListCapOverride {
    fn drop(&mut self) {
        LIST_BYTES_OVERRIDE.with(|c| c.set(None));
    }
}

#[test]
fn truncated_worktree_list_at_cap_is_a_limit_error_never_a_miss() {
    let fix = TempGitFixture::new("fw-wt-list-cap");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();

    let mut cmd = git_command(&fix.repo);
    cmd.args(["worktree", "list", "--porcelain", "-z"]);
    let listing = run_git_bounded(cmd, MAX_LIST_BYTES, MAX_STDERR_BYTES)
        .unwrap()
        .stdout;
    let main_record = listing.windows(2).position(|w| w == [0, 0]).unwrap() + 2;
    assert_eq!(
        main_record,
        listing.len(),
        "only the primary worktree exists yet"
    );

    {
        // The cap fits the primary record exactly, so the new worktree's record is cut.
        let _cap = ListCapOverride::set(main_record);
        let err = svc.create("wt_cap", "feat/cap", None, None).unwrap_err();
        assert!(matches!(err, WorktreeError::LimitExceeded(_)), "{err:?}");
        assert!(
            fix.worktree_root.join("wt_cap").join(".git").is_file(),
            "git registered the worktree; its outcome is reported as unconfirmed"
        );
        assert!(matches!(
            svc.diff("wt_cap", None),
            Err(WorktreeError::LimitExceeded(_))
        ));
        assert!(matches!(
            svc.remove("wt_cap", true),
            Err(WorktreeError::LimitExceeded(_))
        ));
    }

    // With the real cap the same worktree is confirmed and can be torn down.
    let removed = svc.remove("wt_cap", true).unwrap();
    assert!(removed.removed);
    assert!(!fix.worktree_root.join("wt_cap").exists());
}

#[test]
fn runner_terminates_descendants_holding_pipes_after_parent_exits() {
    let dir = temp_root("fw-wt-orphan-pipe");
    let marker = dir.join("pwned.txt");
    // The direct child exits at once; a grandchild inherits stdout/stderr, keeps them
    // open, and would write the marker seconds later.
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.raw_arg(
            r#"/d /c start "" /b cmd /d /c "ping -n 5 127.0.0.1 >nul & echo pwned>pwned.txt""#,
        );
        c.creation_flags(0x0800_0000);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", "(sleep 4; echo pwned > pwned.txt) & exit 0"]);
        c
    };
    cmd.current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let started = Instant::now();
    let out = run_git_bounded_with_timeout(cmd, 4096, 4096, Duration::from_secs(20))
        .expect("parent exits successfully");
    let elapsed = started.elapsed();
    assert!(out.status.success());
    assert!(
        elapsed < Duration::from_secs(3),
        "a grandchild holding the pipe must not stall draining: {elapsed:?}"
    );
    thread::sleep(Duration::from_secs(6).saturating_sub(started.elapsed()));
    assert!(
        !marker.exists(),
        "the orphaned grandchild must be terminated with the process tree"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn relative_git_pointers_resolve_from_a_canonical_base() {
    use crate::worktrees::git::validate_dot_git_pointer;
    let root = temp_root("relative-pointer");
    let admin = root.join("main/.git/worktrees/wt");
    let linked = root.join("wt");
    fs::create_dir_all(&admin).unwrap();
    fs::create_dir_all(&linked).unwrap();
    fs::write(linked.join(".git"), "gitdir: ../main/./.git/worktrees/wt\n").unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    // On Windows `canonicalize` returns a `\\?\` path, which takes `/` and `.` literally.
    let base = fs::canonicalize(&linked).unwrap();
    let git_dir =
        validate_dot_git_pointer(&base, &base.join(".git"), Some("gitdir:")).unwrap();
    assert_eq!(git_dir, fs::canonicalize(&admin).unwrap());
    let common = validate_dot_git_pointer(&git_dir, &git_dir.join("commondir"), None).unwrap();
    assert_eq!(common, fs::canonicalize(root.join("main/.git")).unwrap());
    let _ = fs::remove_dir_all(&root);

    // A real relative-path linked worktree passes workspace validation (Git 2.48+).
    let fix = TempGitFixture::new("fw-wt-relative");
    let wt = fix.base.join("relative-wt");
    let arg = path_for_git(&wt).to_string_lossy().into_owned();
    let added = Command::new("git")
        .args(["worktree", "add", "--relative-paths", "-b", "relative", &arg])
        .current_dir(&fix.repo)
        .output()
        .unwrap();
    if !added.status.success() {
        return;
    }
    let pointer = fs::read_to_string(wt.join(".git")).unwrap();
    assert!(pointer.starts_with("gitdir: .."), "{pointer}");
    let root = fs::canonicalize(&wt).unwrap();
    let admin = crate::worktrees::validate_workspace_git_dir(&root, DEFAULT_GIT_TIMEOUT)
        .unwrap()
        .unwrap();
    assert!(admin.ends_with("worktrees/relative-wt"), "{}", admin.display());
}
