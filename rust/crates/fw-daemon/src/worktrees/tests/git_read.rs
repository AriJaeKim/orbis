//! Differential tests. Git constructs each fixture and supplies the independent oracle.
use super::{TempGitFixture, WorktreeService, run_test_git as git};
use crate::merge_train::{GitMergeTreeOps, SystemGitMergeTree};
use crate::worktrees::{git::git_command, handoff_git, validation::path_for_git};
use fw_core::git_read::Repository;
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn head(path: &Path) -> String {
    git(path, &["rev-parse", "--verify", "HEAD"])
        .trim()
        .to_owned()
}

fn check_refs(path: &Path) {
    let repo = Repository::open(path).filter(|repo| !repo.has_includes()).unwrap();
    let branch = git(path, &["branch", "--show-current"]);
    assert_eq!(repo.branch().as_deref().unwrap_or_default(), branch.trim());
    assert_eq!(repo.head().unwrap(), head(path));
    assert_eq!(
        Repository::private_head(repo.git_dir()).unwrap(),
        head(path)
    );
    assert_eq!(repo.commit("HEAD").unwrap(), head(path));
    for (option, actual) in [
        ("--absolute-git-dir", repo.git_dir()),
        ("--git-common-dir", repo.common_dir()),
    ] {
        let expected = git(path, &["rev-parse", option]);
        assert_eq!(
            actual.canonicalize().unwrap(),
            path.join(expected.trim()).canonicalize().unwrap()
        );
    }
}

fn paths(raw: &str) -> BTreeSet<String> {
    raw.split_terminator('\0').map(str::to_owned).collect()
}

fn check_status(path: &Path, base: &str) {
    let status = Repository::open(path)
        .unwrap()
        .status(base, true, 100)
        .unwrap();
    let diff = |filter| {
        paths(&git(
            path,
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                filter,
                base,
                "--",
            ],
        ))
    };
    let untracked = paths(&git(
        path,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    ));
    assert_eq!(
        status.live,
        &paths(&git(path, &["ls-files", "-z"])) | &untracked
    );
    assert_eq!(status.changed, &diff("--diff-filter=d") | &untracked);
    assert_eq!(status.deleted, &diff("--diff-filter=D") - &untracked);
}

fn check_diff(path: &Path, base: &str) {
    let tip = head(path);
    let oracle = git(
        path,
        &[
            "diff-tree",
            "-r",
            "--name-status",
            "--no-renames",
            "-z",
            base,
            &tip,
        ],
    );
    let repo = Repository::open(path).unwrap();
    assert_eq!(
        repo.name_status(base, &tip, oracle.len(), deadline())
            .unwrap(),
        oracle
    );
    assert!(
        repo.name_status(base, &tip, oracle.len() - 1, deadline())
            .is_none()
    );
}

#[test]
fn packed_refs_and_annotated_tag() {
    let f = TempGitFixture::new("gix-packed");
    git(&f.repo, &["remote", "add", "origin", "gh:owner/project"]);
    git(
        &f.repo,
        &["config", "url.https://github.com/.insteadOf", "gh:"],
    );
    let reader = Repository::open(&f.repo).unwrap();
    assert_eq!(reader.local_origin().unwrap(), "gh:owner/project");
    assert_eq!(
        reader.fetch_origin().unwrap(),
        git(&f.repo, &["remote", "get-url", "origin"]).trim()
    );
    git(&f.repo, &["tag", "-a", "release", "-m", "tag"]);
    git(&f.repo, &["pack-refs", "--all", "--prune"]);
    check_refs(&f.repo);
    assert_eq!(
        Repository::open(&f.repo)
            .unwrap()
            .commit("release")
            .unwrap(),
        git(&f.repo, &["rev-parse", "release^{commit}"]).trim()
    );
}

#[test]
fn detached_head() {
    let f = TempGitFixture::new("gix-detach");
    git(&f.repo, &["checkout", "--detach"]);
    check_refs(&f.repo);
}

#[test]
fn shallow_clone() {
    let f = TempGitFixture::new("gix-shallow");
    git(&f.repo, &["commit", "--allow-empty", "-m", "tip"]);
    git(
        &f.repo,
        &["clone", "--no-local", "--depth=1", ".", "../clone"],
    );
    let clone = f.base.join("clone");
    assert_eq!(
        git(&clone, &["rev-parse", "--is-shallow-repository"]).trim(),
        "true"
    );
    check_refs(&clone);
    assert!(Repository::open(&clone).unwrap().commit("HEAD~1").is_none());
}

#[test]
fn corrupt_linked_head_does_not_hide_other_worktrees() {
    let f = TempGitFixture::new("gix-corrupt");
    git(&f.repo, &["worktree", "add", "-b", "good", "../good"]);
    let expected = git(&f.repo, &["worktree", "list", "--porcelain", "-z"]);
    git(&f.repo, &["worktree", "add", "-b", "broken", "../broken"]);
    let broken = Repository::open(&f.base.join("broken")).unwrap();
    fs::write(broken.git_dir().join("HEAD"), b"invalid head\n").unwrap();
    let repo = Repository::open(&f.repo).unwrap();
    let (actual, truncated) = repo.worktrees(65536, deadline()).unwrap();
    assert!(!truncated);
    assert_eq!(actual, expected.as_bytes());
}

#[test]
fn workspace_context_discovers_parent_without_loosening_checkout_validation() {
    let f = TempGitFixture::new("gix-subdir");
    let subdir = f.repo.join("src/nested");
    fs::create_dir_all(&subdir).unwrap();
    assert!(Repository::open(&subdir).is_none());
    for args in [
        &["branch", "--show-current"][..],
        &["rev-parse", "--verify", "HEAD"],
    ] {
        let actual = crate::workspace_routes::run_git_bounded(&subdir, args).unwrap();
        assert_eq!(actual, (git(&subdir, args).trim().to_owned(), false));
    }
}

#[test]
fn linked_worktree_and_private_head() {
    let f = TempGitFixture::new("gix-linked");
    git(
        &f.repo,
        &["worktree", "add", "-b", "topic", "../linked tree"],
    );
    let linked = f.base.join("linked tree");
    git(&linked, &["commit", "--allow-empty", "-m", "linked"]);
    check_refs(&linked);
    for root in [&f.repo, &linked] {
        let reader = Repository::open(root).unwrap();
        let (list, truncated) = reader.worktrees(65536, deadline()).unwrap();
        assert!(!truncated);
        assert_eq!(
            list,
            git(root, &["worktree", "list", "--porcelain", "-z"]).as_bytes()
        );
        assert_eq!(
            Repository::from_git_dir(reader.git_dir())
                .unwrap()
                .head()
                .unwrap(),
            head(root)
        );
    }
}

#[test]
fn dirty_worktree() {
    let f = TempGitFixture::new("gix-dirty");
    fs::write(f.repo.join("README.md"), "changed").unwrap();
    fs::write(f.repo.join("untracked"), "new").unwrap();
    check_status(&f.repo, &head(&f.repo));
}

#[test]
fn rename_is_delete_plus_add() {
    let f = TempGitFixture::new("gix-rename");
    let base = head(&f.repo);
    git(&f.repo, &["mv", "README.md", "renamed file"]);
    check_status(&f.repo, &base);
    git(&f.repo, &["commit", "-m", "rename"]);
    check_diff(&f.repo, &base);
}

#[test]
fn unicode_paths() {
    let f = TempGitFixture::new("gix-unicode");
    let base = head(&f.repo);
    fs::write(f.repo.join("æ—¥æœ¬èªž cafÃ©.md"), "content").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "unicode"]);
    check_diff(&f.repo, &base);
    check_status(&f.repo, &base);
}

#[test]
fn tab_and_space_in_tree_entry() {
    let f = TempGitFixture::new("gix-tab");
    let base = head(&f.repo);
    // Index only, so the filename never has to be materialized on NTFS.
    let blob = git(&f.repo, &["rev-parse", "HEAD:README.md"]);
    git(
        &f.repo,
        &[
            "-c",
            "core.protectNTFS=false",
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            blob.trim(),
            "tab\t space",
        ],
    );
    git(
        &f.repo,
        &["-c", "core.protectNTFS=false", "commit", "-m", "tab"],
    );
    check_diff(&f.repo, &base);
}

#[test]
fn ignored_and_nested_untracked_files() {
    let f = TempGitFixture::new("gix-ignore");
    git(&f.repo, &["config", "status.showUntrackedFiles", "no"]);
    fs::write(f.repo.join(".gitignore"), "*.tmp\n").unwrap();
    fs::create_dir(f.repo.join("nested")).unwrap();
    fs::write(f.repo.join("nested/a.tmp"), "ignore").unwrap();
    fs::write(f.repo.join("nested/b"), "include").unwrap();
    check_status(&f.repo, &head(&f.repo));
}

#[test]
fn staged_add_and_unstaged_delete() {
    let f = TempGitFixture::new("gix-stage");
    fs::write(f.repo.join("staged"), "new").unwrap();
    git(&f.repo, &["add", "staged"]);
    fs::remove_file(f.repo.join("README.md")).unwrap();
    check_status(&f.repo, &head(&f.repo));
}

#[test]
fn nested_packed_objects() {
    let f = TempGitFixture::new("gix-pack");
    let base = head(&f.repo);
    fs::create_dir_all(f.repo.join("dir/sub")).unwrap();
    fs::write(f.repo.join("dir/sub/file"), "new").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "nested"]);
    git(&f.repo, &["repack", "-ad"]);
    check_diff(&f.repo, &base);
}

#[test]
fn unborn_branch_and_non_root() {
    let f = TempGitFixture::new("gix-unborn");
    git(&f.repo, &["checkout", "--orphan", "unborn"]);
    let repo = Repository::open(&f.repo).unwrap();
    assert_eq!(
        repo.branch().unwrap(),
        git(&f.repo, &["branch", "--show-current"]).trim()
    );
    assert!(repo.head().is_none());
    assert!(
        !git_command(&f.repo)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::create_dir(f.repo.join("child")).unwrap();
    assert!(Repository::open(&f.repo.join("child")).is_none());
}

#[test]
fn zero_git_children() {
    // Isolate Trace2 from all the parallel tests, without mutating process globals.
    if let Some(root) = std::env::var_os("FW_GIT_READ_FIXTURE") {
        let root = Path::new(&root);
        let repo = root.join("repo");
        let reader = Repository::open(&repo).unwrap();
        let head = reader.head().unwrap();
        let base = reader.commit("HEAD~1").unwrap();
        assert_eq!(reader.branch().unwrap(), "main");
        assert!(reader.status(&base, true, 100).is_some());
        let service = WorktreeService::new(root.join("wt-root"), &repo).unwrap();
        assert_eq!(service.list().unwrap().len(), 1);
        let topic_wt = root.join("wt-root/topic");
        let direct_diff = crate::worktrees::diff::worktree_diff(&topic_wt, None).unwrap();
        let svc_diff = service.diff("topic", None).unwrap();
        assert_eq!(direct_diff, svc_diff);
        assert!(direct_diff.status.contains("RM"));
        assert!(direct_diff.status.contains("?? untracked.txt"));
        assert!(direct_diff.diff.contains("+wt edit"));
        assert!(direct_diff.diff_stat.contains("Bin"));
        assert_eq!(
            handoff_git(&repo, &["rev-parse", "--verify", "HEAD"]).unwrap(),
            head
        );
        assert_eq!(
            crate::workspace_routes::run_git_bounded(&repo, &["branch", "--show-current"])
                .unwrap()
                .0,
            "main"
        );
        assert_eq!(
            SystemGitMergeTree::default()
                .touched_paths(&repo, &base, &head)
                .unwrap()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 0);
        assert_eq!(
            crate::workspace_routes::CONTEXT_GIT_SPAWNS.with(std::cell::Cell::get),
            0
        );
        return;
    }
    let f = TempGitFixture::new("gix-zero");
    fs::write(f.repo.join("file"), "new\n").unwrap();
    fs::write(f.repo.join("rename_src.txt"), "rename body line 1\nline 2\n").unwrap();
    fs::write(f.repo.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "second"]);
    git(
        &f.repo,
        &["worktree", "add", "-b", "topic", "../wt-root/topic"],
    );
    let topic_wt = f.base.join("wt-root/topic");
    git(&topic_wt, &["mv", "rename_src.txt", "rename_dst.txt"]);
    fs::write(
        topic_wt.join("rename_dst.txt"),
        "rename body line 1\nwt edit\n",
    )
    .unwrap();
    fs::write(topic_wt.join("blob.bin"), [0u8, 9, 8, 7, 6]).unwrap();
    fs::write(topic_wt.join("untracked.txt"), "new\n").unwrap();
    assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
    let trace = path_for_git(&f.base.join("trace.json"));
    let trace_path = trace.to_str().unwrap().replace('\\', "/");
    let control = Command::new("git")
        .arg("version")
        .env("GIT_TRACE2_EVENT", &trace_path)
        .output()
        .unwrap();
    assert!(control.status.success());
    let count = || {
        fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .filter(|line| line.contains(r#""event":"start""#))
            .count()
    };
    let baseline = count();
    assert!(baseline > 0);
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--test-threads=4",
        ])
        .env("FW_GIT_READ_FIXTURE", &f.base)
        .env("GIT_TRACE2_EVENT", &trace_path)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(count() - baseline, 0, "git children traced during reads");
}

#[test]
fn nonstandard_metadata_uses_bounded_git_fallback() {
    let f = TempGitFixture::new("gix-fallback");
    git(&f.repo, &["config", "include.path", "optional-config"]);
    assert!(Repository::open(&f.repo).unwrap().has_includes());
    let expected = head(&f.repo);
    assert_eq!(handoff_git(&f.repo, &["rev-parse", "--verify", "HEAD"]).as_ref(), Some(&expected));
    assert!(WorktreeService::new(&f.worktree_root, &f.repo).is_ok());
    let list = git(&f.repo, &["worktree", "list", "--porcelain", "-z"]);
    super::super::GIT_SPAWNS.with(|n| n.set(0));
    crate::workspace_routes::CONTEXT_GIT_SPAWNS.with(|n| n.set(0));
    let out = super::super::git::read_worktree_registry(&f.repo, Duration::from_secs(5)).unwrap();
    assert_eq!(out.stdout, list.as_bytes());
    assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 1);
    assert_eq!(
        crate::workspace_routes::run_git_bounded(&f.repo, &["rev-parse", "--verify", "HEAD"]),
        Some((expected, false))
    );
    assert_eq!(
        crate::workspace_routes::CONTEXT_GIT_SPAWNS.with(std::cell::Cell::get),
        1
    );
}

fn oracle_diff(wt: &Path) -> (String, String, String) {
    let raw_status = git(
        wt,
        &[
            "-c",
            "core.quotepath=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--ignore-submodules=all",
            "--",
        ],
    );
    let (status, _) =
        crate::worktrees::diff::process_status_output(raw_status.as_bytes(), false);
    let stat = git(
        wt,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "--stat",
            "--",
        ],
    );
    let patch = git(
        wt,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "--",
        ],
    );
    (status, stat, patch)
}

#[test]
fn differential_worktree_diff_matches_git_oracle_across_states() {
    let f = TempGitFixture::new("gix-diff-oracle");
    let utf8_name = "café_日本語.txt";
    fs::write(f.repo.join("src.txt"), "alpha\nbeta\ngamma\n").unwrap();
    fs::write(f.repo.join("empty_del.txt"), "").unwrap();
    fs::write(f.repo.join("text_del.txt"), "only one line\n").unwrap();
    fs::write(f.repo.join("no_nl_old.txt"), "a\nb").unwrap();
    fs::write(f.repo.join("no_nl_new.txt"), "a\nb\n").unwrap();
    fs::write(f.repo.join("no_nl_both.txt"), "a\nb").unwrap();
    fs::write(f.repo.join("no_nl_ctx.txt"), "a\nb").unwrap();
    fs::write(f.repo.join("func.rs"), "fn alpha() {\n    let x = 1;\n    let y = 2;\n    let z = 3;\n    let w = 4;\n    let v = x + y + z + w;\n}\n").unwrap();
    fs::write(f.repo.join(utf8_name), "line one\n").unwrap();
    fs::write(f.repo.join("bin_mod.bin"), [0u8, 1, 2, 3, 255]).unwrap();
    fs::write(f.repo.join("bin_del.bin"), [0u8, 4, 5]).unwrap();
    fs::create_dir_all(f.repo.join("sub")).unwrap();
    fs::write(f.repo.join("sub/nested.txt"), "one\ntwo\n").unwrap();
    fs::write(f.repo.join("assume.txt"), "keep\n").unwrap();
    fs::write(f.repo.join("skip.txt"), "skip\n").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "seed oracle"]);

    // 1. Clean tree: 0 spawns and empty output.
    super::super::GIT_SPAWNS.with(|n| n.set(0));
    let clean = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
    assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 0);
    assert_eq!((clean.status.as_str(), clean.diff_stat.as_str(), clean.diff.as_str()), ("", "", ""));

    // 2. Mixed staged rename + unstaged edit (RM), staged add/delete, untracked dir,
    //    EOF-newline combinations, deleted empty/text/binary files, UTF-8 CJK, func ctx,
    //    and assume-unchanged / skip-worktree.
    git(&f.repo, &["mv", "src.txt", "dst.txt"]);
    fs::write(f.repo.join("dst.txt"), "alpha\nbeta-mod\ngamma\n").unwrap();
    fs::write(f.repo.join("staged_new.txt"), "added\n").unwrap();
    git(&f.repo, &["add", "staged_new.txt"]);
    fs::remove_file(f.repo.join("empty_del.txt")).unwrap();
    fs::remove_file(f.repo.join("text_del.txt")).unwrap();
    fs::remove_file(f.repo.join("bin_del.bin")).unwrap();
    fs::write(f.repo.join("no_nl_old.txt"), "a\nb\n").unwrap();
    fs::write(f.repo.join("no_nl_new.txt"), "a\nb").unwrap();
    fs::write(f.repo.join("no_nl_both.txt"), "a\nc").unwrap();
    fs::write(f.repo.join("no_nl_ctx.txt"), "top\na\nb").unwrap();
    fs::write(f.repo.join("func.rs"), "fn alpha() {\n    let x = 1;\n    let y = 2;\n    let z = 3;\n    let w = 4;\n    let v = x + y + z + w + 1;\n}\n").unwrap();
    fs::write(f.repo.join(utf8_name), "line one\nrésumé\n").unwrap();
    fs::write(f.repo.join("bin_mod.bin"), [0u8, 9, 8, 7, 6, 5]).unwrap();
    fs::write(f.repo.join("sub/nested.txt"), "one\ntwo edited\n").unwrap();
    fs::create_dir_all(f.repo.join("untracked_dir/inner")).unwrap();
    fs::write(f.repo.join("untracked_dir/inner/a.txt"), "new\n").unwrap();
    git(&f.repo, &["update-index", "--assume-unchanged", "assume.txt"]);
    fs::write(f.repo.join("assume.txt"), "ignored dirty\n").unwrap();
    git(&f.repo, &["update-index", "--skip-worktree", "skip.txt"]);
    fs::write(f.repo.join("skip.txt"), "ignored skip\n").unwrap();

    let (exp_status, exp_stat, exp_patch) = oracle_diff(&f.repo);
    super::super::GIT_SPAWNS.with(|n| n.set(0));
    let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
    assert_eq!(
        super::super::GIT_SPAWNS.with(std::cell::Cell::get),
        0,
        "oracle states must run purely in Rust with 0 git spawns"
    );
    assert_eq!(actual.status, exp_status);
    assert_eq!(actual.diff_stat, exp_stat);
    assert_eq!(actual.diff, exp_patch);

    // 3. status.showUntrackedFiles=all expands untracked_dir/inner/a.txt.
    git(&f.repo, &["config", "status.showUntrackedFiles", "all"]);
    let (exp_status_all, exp_stat_all, exp_patch_all) = oracle_diff(&f.repo);
    super::super::GIT_SPAWNS.with(|n| n.set(0));
    let actual_all = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
    assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 0);
    assert_eq!(actual_all.status, exp_status_all);
    assert!(actual_all.status.contains("?? untracked_dir/inner/a.txt"));
    assert_eq!(actual_all.diff_stat, exp_stat_all);
    assert_eq!(actual_all.diff, exp_patch_all);
}

#[test]
fn fallback_triggers_cleanly_on_submodule_conflict_filter_symlink_and_autocrlf() {
    // 1. Submodule gitlink (160000) falls back to git.exe.
    {
        let f = TempGitFixture::new("gix-fb-sub");
        let sub_sha = head(&f.repo);
        git(
            &f.repo,
            &["update-index", "--add", "--cacheinfo", &format!("160000,{sub_sha},sub")],
        );
        fs::write(f.repo.join("README.md"), "hello world\nsub fb\n").unwrap();
        let (exp_status, exp_stat, exp_patch) = oracle_diff(&f.repo);
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
        assert_eq!((actual.status, actual.diff_stat, actual.diff), (exp_status, exp_stat, exp_patch));
    }

    // 2. Filter driver config falls back and neutralizes the filter command.
    {
        let f = TempGitFixture::new("gix-fb-filter");
        let marker = f.base.join("filter_should_not_run.txt");
        let marker_posix = path_for_git(&marker).to_string_lossy().replace('\\', "/");
        git(
            &f.repo,
            &["config", "filter.demo.clean", &format!("sh -c 'echo pwned > \"{marker_posix}\"; cat'")],
        );
        fs::write(f.repo.join("README.md"), "hello world\nfilter fb\n").unwrap();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
        assert!(!marker.exists());
        assert!(actual.diff.contains("+filter fb"));
    }

    // 3. Symlink index entry (120000) falls back to git.exe (works without symlink privileges).
    {
        let f = TempGitFixture::new("gix-fb-symlink");
        let oid = git(&f.repo, &["rev-parse", "HEAD:README.md"]);
        git(
            &f.repo,
            &["update-index", "--add", "--cacheinfo", &format!("120000,{},link", oid.trim())],
        );
        fs::write(f.repo.join("link"), "target-updated").unwrap();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
        assert!(actual.status.contains("link"));
    }

    // 4. core.autocrlf=true falls back to git.exe.
    {
        let f = TempGitFixture::new("gix-fb-autocrlf");
        git(&f.repo, &["config", "core.autocrlf", "true"]);
        fs::write(f.repo.join("README.md"), "hello world\r\nautocrlf\r\n").unwrap();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
        assert!(actual.diff.contains("+autocrlf"));
    }

    // 5. Custom .gitattributes diff driver falls back to git.exe.
    {
        let f = TempGitFixture::new("gix-fb-attrs");
        fs::write(f.repo.join(".gitattributes"), "*.md diff=custom\n").unwrap();
        fs::write(f.repo.join("README.md"), "hello world\nattr fb\n").unwrap();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
        assert!(actual.diff.contains("+attr fb"));
    }

    // 6. Intent-to-add (`git add -N`) falls back to git.exe.
    {
        let f = TempGitFixture::new("gix-fb-ita");
        fs::write(f.repo.join("ita.txt"), "intent\n").unwrap();
        git(&f.repo, &["add", "-N", "ita.txt"]);
        let (exp_status, exp_stat, exp_patch) = oracle_diff(&f.repo);
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
        assert_eq!((actual.status, actual.diff_stat, actual.diff), (exp_status, exp_stat, exp_patch));
    }

    // 7. Unmerged conflict stage falls back to git.exe.
    {
        let f = TempGitFixture::new("gix-fb-conflict");
        let oid = git(&f.repo, &["rev-parse", "HEAD:README.md"]);
        let entry = format!("100644 {} 2\tconflict.txt\n", oid.trim());
        let mut child = Command::new("git")
            .args(["-C", f.repo.to_str().unwrap(), "update-index", "--index-info"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child.stdin.as_mut().unwrap().write_all(entry.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
        fs::write(f.repo.join("conflict.txt"), "ours\n").unwrap();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert!(super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0);
        assert!(actual.status.contains("conflict.txt"));
    }

    // 8. Custom diff config keys fall back to git.exe.
    for (key, value) in [
        ("diff.orderFile", "order.txt"),
        ("diff.srcPrefix", "src/"),
        ("diff.dstPrefix", "dst/"),
        ("diff.statGraphWidth", "20"),
        ("diff.statNameWidth", "30"),
    ] {
        let f = TempGitFixture::new("gix-fb-cfg");
        if key == "diff.orderFile" {
            fs::write(f.repo.join(value), "README.md\n").unwrap();
        }
        git(&f.repo, &["config", key, value]);
        fs::write(f.repo.join("README.md"), "hello world\ncfg fb\n").unwrap();
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert!(
            super::super::GIT_SPAWNS.with(std::cell::Cell::get) > 0,
            "{key}={value} must fall back to git.exe"
        );
        assert!(actual.diff.contains("+cfg fb"));
    }
}

#[test]
fn differential_stat_and_header_edge_cases_match_git_oracle() {
    let make_lines = |prefix: &str, count: usize| {
        (0..count).fold(String::new(), |mut acc, i| {
            use std::fmt::Write;
            let _ = writeln!(acc, "{prefix}{i}");
            acc
        })
    };
    let assert_matches = |f: &TempGitFixture, label: &str| {
        let (exp_status, exp_stat, exp_patch) = oracle_diff(&f.repo);
        super::super::GIT_SPAWNS.with(|n| n.set(0));
        let actual = crate::worktrees::diff::worktree_diff(&f.repo, None).unwrap();
        assert_eq!(
            super::super::GIT_SPAWNS.with(std::cell::Cell::get),
            0,
            "{label}: expected 0 git spawns"
        );
        assert_eq!(actual.status, exp_status, "{label}: status mismatch");
        assert_eq!(actual.diff_stat, exp_stat, "{label}: stat mismatch");
        assert_eq!(actual.diff, exp_patch, "{label}: patch mismatch");
    };

    // (a) Path >50 chars (slash boundary abbreviation + long non-slash fallback).
    {
        let f = TempGitFixture::new("gix-stat-long");
        let long_path = "a_very_long_directory_name/another_segment/file_with_long_name_123456.txt";
        let long_flat = "x".repeat(75);
        fs::create_dir_all(f.repo.join("a_very_long_directory_name/another_segment")).unwrap();
        fs::write(f.repo.join(long_path), "old\n").unwrap();
        fs::write(f.repo.join(&long_flat), "old\n").unwrap();
        git(&f.repo, &["add", "."]);
        git(&f.repo, &["commit", "-m", "seed long"]);
        fs::write(f.repo.join(long_path), "new\n").unwrap();
        fs::write(f.repo.join(&long_flat), "new\n").unwrap();
        assert_matches(&f, "long path");
    }

    // (b) >80 changed lines with mixed add/delete + trailing ASCII whitespace in func context.
    {
        let f = TempGitFixture::new("gix-stat-mixed");
        let old_big = format!("{}{}", make_lines("d", 60), make_lines("c", 10));
        let new_big = format!("{}{}", make_lines("i", 40), make_lines("c", 10));
        fs::write(f.repo.join("mixed.txt"), &old_big).unwrap();
        fs::write(f.repo.join("other.txt"), make_lines("m", 100)).unwrap();
        fs::write(f.repo.join("fn_ws.rs"), format!("fn alpha() {{   \t  \n{}", "    a\n".repeat(8))).unwrap();
        git(&f.repo, &["add", "."]);
        git(&f.repo, &["commit", "-m", "seed mixed"]);
        fs::write(f.repo.join("mixed.txt"), &new_big).unwrap();
        fs::write(f.repo.join("other.txt"), make_lines("n", 100)).unwrap();
        fs::write(f.repo.join("fn_ws.rs"), format!("fn alpha() {{   \t  \n{}    b\n", "    a\n".repeat(7))).unwrap();
        assert_matches(&f, "mixed >80 lines and func ws");
    }

    // (c) Binary + >=1000-line file (right-aligned Bin with 4-digit count width).
    {
        let f = TempGitFixture::new("gix-stat-bin1000");
        fs::write(f.repo.join("thousand.txt"), make_lines("a", 1050)).unwrap();
        fs::write(f.repo.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
        git(&f.repo, &["add", "."]);
        git(&f.repo, &["commit", "-m", "seed bin1000"]);
        fs::write(f.repo.join("thousand.txt"), make_lines("b", 1050)).unwrap();
        fs::write(f.repo.join("blob.bin"), [0u8, 9, 8, 7, 6]).unwrap();
        assert_matches(&f, "binary + >=1000 lines");
    }

    // (d) Filename containing spaces (modified and deleted trailing \t headers).
    {
        let f = TempGitFixture::new("gix-stat-spaces");
        fs::write(f.repo.join("file with space.txt"), "one\n").unwrap();
        fs::write(f.repo.join("del with space.txt"), "bye\n").unwrap();
        git(&f.repo, &["add", "."]);
        git(&f.repo, &["commit", "-m", "seed spaces"]);
        fs::write(f.repo.join("file with space.txt"), "two\n").unwrap();
        fs::remove_file(f.repo.join("del with space.txt")).unwrap();
        assert_matches(&f, "filenames with spaces");
    }
}

include!("git_read_phase2.rs");
