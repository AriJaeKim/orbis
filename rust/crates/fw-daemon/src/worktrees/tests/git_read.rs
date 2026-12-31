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
            1
        );
        assert_eq!(super::super::GIT_SPAWNS.with(std::cell::Cell::get), 0);
        assert_eq!(
            crate::workspace_routes::CONTEXT_GIT_SPAWNS.with(std::cell::Cell::get),
            0
        );
        return;
    }
    let f = TempGitFixture::new("gix-zero");
    fs::write(f.repo.join("file"), "new").unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-m", "second"]);
    git(
        &f.repo,
        &["worktree", "add", "-b", "topic", "../wt-root/topic"],
    );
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
