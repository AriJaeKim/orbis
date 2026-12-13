//! Shared Git fixtures, lifecycle and path validation tests.

use super::diff::worktree_diff;
use super::git::{git_command, run_git_bounded};
use super::lifecycle::{
    create_worktree, ignored_untracked_count, remove_worktree, remove_worktree_with_options,
};
use super::service::WorktreeService;
use super::validation::{
    validate_worktree_root, verify_tree_no_reparse_bounded, verify_worktree_absent,
};
use super::{DEFAULT_DIFF_MAX_BYTES, IGNORED_SCAN_OVERRIDE, WorktreeConfig, WorktreeError};
use crate::storage::tests::{RedirectGuard, temp_root};
use fw_core::secrets;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

mod diff;
mod git;
mod review;

pub(crate) struct TempGitFixture {
    pub(crate) base: PathBuf,
    pub(crate) repo: PathBuf,
    pub(crate) worktree_root: PathBuf,
    pub(crate) outside: PathBuf,
}

impl TempGitFixture {
    pub(crate) fn new(prefix: &str) -> Self {
        let base = temp_root(prefix);
        let repo = base.join("repo");
        let worktree_root = base.join("wt-root");
        let outside = base.join("outside");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&worktree_root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        run_test_git(&repo, &["init", "-b", "main"]);
        run_test_git(&repo, &["config", "user.email", "test@example.com"]);
        run_test_git(&repo, &["config", "user.name", "Test User"]);
        fs::write(repo.join("README.md"), "hello world\n").unwrap();
        run_test_git(&repo, &["add", "README.md"]);
        run_test_git(&repo, &["commit", "-m", "initial commit"]);

        Self {
            base,
            repo,
            worktree_root,
            outside,
        }
    }
}

impl Drop for TempGitFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

pub(crate) fn run_test_git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = git_command(dir);
    cmd.args(args);
    let out = run_git_bounded(cmd, 64 * 1024, 16 * 1024).unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const LIFECYCLE_BLOCK_OBSERVATION: Duration = Duration::from_millis(500);
const LIFECYCLE_TEST_TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn service_create_waits_for_the_owning_repository_lease() {
    let fix = TempGitFixture::new("fw-wt-create-repo-lease");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let candidate = fix.worktree_root.join("wt_create_lease");
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = crate::workspace_lease::with_workspace_lease(&fix.repo, || {
        let worker = thread::spawn(move || {
            started_tx.send(()).unwrap();
            done_tx
                .send(service.create("wt_create_lease", "feat/create-lease", None, None))
                .unwrap();
        });
        started_rx.recv_timeout(LIFECYCLE_TEST_TIMEOUT).unwrap();
        assert!(matches!(
            done_rx.recv_timeout(LIFECYCLE_BLOCK_OBSERVATION),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(!candidate.exists());
        worker
    });
    assert!(
        done_rx
            .recv_timeout(LIFECYCLE_TEST_TIMEOUT)
            .unwrap()
            .is_ok()
    );
    worker.join().unwrap();
    assert!(candidate.join("README.md").is_file());
}

#[test]
fn service_remove_waits_for_overlapping_turn_start_reservation() {
    use crate::workspace_lease::with_turn_start_reservation;

    let fix = TempGitFixture::new("fw-wt-remove-target-reservation");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    service
        .create("wt_remove_lease", "feat/remove-lease", None, None)
        .unwrap();
    let candidate = fix.worktree_root.join("wt_remove_lease");
    // The reservation's cwd may be a subdirectory, even one yet to be created.
    let nested_cwd = candidate.join("future/subdir");
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = with_turn_start_reservation(nested_cwd, || {
        let worker = thread::spawn(move || {
            started_tx.send(()).unwrap();
            done_tx
                .send(service.remove("wt_remove_lease", false))
                .unwrap();
        });
        started_rx.recv_timeout(LIFECYCLE_TEST_TIMEOUT).unwrap();
        assert!(matches!(
            done_rx.recv_timeout(LIFECYCLE_BLOCK_OBSERVATION),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(candidate.join("README.md").is_file());
        worker
    });
    assert!(
        done_rx
            .recv_timeout(LIFECYCLE_TEST_TIMEOUT)
            .unwrap()
            .unwrap()
            .removed
    );
    worker.join().unwrap();
    assert!(!candidate.exists());
}

#[test]
fn create_and_remove_leave_coordinator_available_after_errors() {
    let fix = TempGitFixture::new("fw-wt-lifecycle-release-on-error");
    let id = "wt_lifecycle_error";
    let branch = "feat/lifecycle-error";
    assert!(matches!(
        create_worktree(&fix.repo, &fix.worktree_root, id, branch, "missing-ref"),
        Err(WorktreeError::InvalidInput(_))
    ));
    create_worktree(&fix.repo, &fix.worktree_root, id, branch, "main").unwrap();
    fs::write(fix.worktree_root.join(id).join("untracked.txt"), "keep").unwrap();
    assert!(matches!(
        remove_worktree(&fix.repo, &fix.worktree_root, id),
        Err(WorktreeError::Conflict(_))
    ));
    assert!(
        remove_worktree_with_options(&fix.repo, &fix.worktree_root, id, true)
            .unwrap()
            .removed
    );
}

fn fixture_with_ignored_worktree(prefix: &str) -> (TempGitFixture, WorktreeService, PathBuf) {
    let fix = TempGitFixture::new(prefix);
    fs::write(fix.repo.join(".gitignore"), ".env\n").unwrap();
    run_test_git(&fix.repo, &["add", ".gitignore"]);
    run_test_git(&fix.repo, &["commit", "-m", "ignore operator env file"]);
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_ignored", "feat/ignored", Some("main"), None)
        .unwrap();
    let path = PathBuf::from(info.path);
    (fix, service, path)
}

#[test]
fn non_force_removal_preserves_ignored_file_and_force_removes_it() {
    let (_fix, service, path) = fixture_with_ignored_worktree("fw-wt-ignored-remove");
    let env_path = path.join(".env");
    let contents = b"private operator data\0\xff\n";
    fs::write(&env_path, contents).unwrap();

    let err = service.remove("wt_ignored", false).unwrap_err();
    assert!(matches!(
        err,
        WorktreeError::IgnoredUntrackedFiles { count: 1 }
    ));
    let message = err.to_string();
    assert!(message.contains("count: 1"));
    assert!(message.contains("ignored untracked files"));
    assert!(!message.contains(".env"));
    assert_eq!(fs::read(&env_path).unwrap(), contents);

    service.remove("wt_ignored", true).unwrap();
    assert!(!path.exists());
}

#[test]
fn incomplete_failed_or_truncated_ignored_inventory_blocks_non_force_removal() {
    for mode in [1, 2] {
        let (_fix, service, path) = fixture_with_ignored_worktree("fw-wt-ignored-incomplete");
        let keep = path.join("operator.note");
        fs::write(&keep, b"keep me").unwrap();
        IGNORED_SCAN_OVERRIDE.with(|slot| slot.set(Some(mode)));
        let err = service.remove("wt_ignored", false).unwrap_err();
        IGNORED_SCAN_OVERRIDE.with(|slot| slot.set(None));
        assert!(matches!(err, WorktreeError::IgnoredInventoryIncomplete));
        assert!(err.to_string().contains("inventory incomplete"));
        assert!(!err.to_string().contains("operator.note"));
        assert_eq!(fs::read(&keep).unwrap(), b"keep me");
    }
    assert!(matches!(
        ignored_untracked_count(b"one\0two", true),
        Err(WorktreeError::IgnoredInventoryIncomplete)
    ));
    assert!(matches!(
        ignored_untracked_count(b"one", false),
        Err(WorktreeError::IgnoredInventoryIncomplete)
    ));
}

#[test]
fn non_force_removal_succeeds_when_inventory_is_clean_and_keeps_dirty_check() {
    let (_fix, service, path) = fixture_with_ignored_worktree("fw-wt-ignored-clean");
    service.remove("wt_ignored", false).unwrap();
    assert!(!path.exists());

    let fix = TempGitFixture::new("fw-wt-ignored-dirty");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_dirty", "feat/dirty", Some("main"), None)
        .unwrap();
    let path = PathBuf::from(info.path);
    fs::write(path.join("README.md"), "modified tracked file\n").unwrap();
    assert!(matches!(
        service.remove("wt_dirty", false),
        Err(WorktreeError::Conflict(_))
    ));
    assert!(path.exists());
}

#[test]
fn create_edit_bounded_diff_and_clean_teardown_leaves_parent_repo_untouched() {
    let fix = TempGitFixture::new("fw-wt-lifecycle");
    let parent_head_before = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
    let parent_status_before = run_test_git(&fix.repo, &["status", "--porcelain=v1"]);

    // 1. Create worktree.
    let info = create_worktree(
        &fix.repo,
        &fix.worktree_root,
        "wt_slice1",
        "feat/test-branch",
        "main",
    )
    .unwrap();
    assert_eq!(info.id, "wt_slice1");
    assert_eq!(info.branch, "feat/test-branch");
    assert_eq!(info.head_sha, parent_head_before.trim());
    let wt_path = PathBuf::from(&info.path);
    assert!(wt_path.is_dir());

    // 2. Edit a tracked file with multi-byte UTF-8 and a large payload + secret line.
    let fake_secret = ["sk", "-ant-", "abcdefghijklmnop1234"].concat();
    let mut content = String::from("hello world\n");
    content.push_str(&format!("secret = \"{fake_secret}\"\n"));
    for i in 0..80 {
        content.push_str(&format!("line {i:03}: cafÃ© rÃ©sumÃ© naÃ¯ve æ—¥æœ¬èªž\n"));
    }
    fs::write(wt_path.join("README.md"), &content).unwrap();

    // 3. Read bounded diff with small cap -> truncated == true, valid UTF-8, secret redacted.
    let small = worktree_diff(&wt_path, Some(256)).unwrap();
    assert!(
        small.truncated,
        "expected diff to be truncated at 256 bytes"
    );
    assert!(!small.status_truncated);
    assert!(!small.stat_truncated);
    assert_eq!(small.max_bytes, 256);
    assert!(small.diff.len() <= 256);
    assert!(small.status.contains("M README.md"));
    assert!(small.diff_stat.contains("README.md"));
    assert!(!small.diff.contains(&fake_secret));
    assert!(small.diff.contains(secrets::REDACTED));

    // Read full diff with default cap (None -> 64 KiB) -> truncated == false, secret redacted.
    let full = worktree_diff(&wt_path, None).unwrap();
    assert!(!full.truncated);
    assert_eq!(full.max_bytes, DEFAULT_DIFF_MAX_BYTES);
    assert!(!full.diff.contains(&fake_secret));
    assert!(full.diff.contains(secrets::REDACTED));
    assert!(full.diff.contains("cafÃ© rÃ©sumÃ©"));

    // 4. Clean teardown refuses dirty worktree without force (Conflict).
    let dirty_err = remove_worktree(&fix.repo, &fix.worktree_root, "wt_slice1").unwrap_err();
    assert!(
        matches!(dirty_err, WorktreeError::Conflict(_)),
        "expected Conflict on dirty worktree, got {dirty_err:?}"
    );
    assert!(wt_path.is_dir());

    // Restore clean working tree in worktree, then clean teardown succeeds without --force.
    fs::write(wt_path.join("README.md"), "hello world\n").unwrap();
    let removed = remove_worktree(&fix.repo, &fix.worktree_root, "wt_slice1").unwrap();
    assert!(removed.removed);
    assert_eq!(removed.id, "wt_slice1");
    assert!(!wt_path.exists());

    // Parent repo is completely untouched.
    assert_eq!(
        run_test_git(&fix.repo, &["rev-parse", "HEAD"]),
        parent_head_before
    );
    assert_eq!(
        run_test_git(&fix.repo, &["status", "--porcelain=v1"]),
        parent_status_before
    );
    assert_eq!(
        fs::read_to_string(fix.repo.join("README.md")).unwrap(),
        "hello world\n"
    );
}

#[test]
fn rejects_flag_injection_branches_and_base_refs() {
    let fix = TempGitFixture::new("fw-wt-flags");
    for bad_branch in [
        "--upload-pack=evil",
        "-b",
        "-f",
        "-",
        "",
        "HEAD",
        "feat..bad",
        "../escape",
        "/leading",
        "trailing/",
        "a//b",
        "a/.hidden",
        "branch.lock",
        "a b",
        "a\nb",
        "a\0b",
        "a:b",
        "a~1",
        "a^1",
        "@{0}",
    ] {
        let err =
            create_worktree(&fix.repo, &fix.worktree_root, "wt1", bad_branch, "main").unwrap_err();
        assert!(
            matches!(err, WorktreeError::InvalidInput(_)),
            "branch {bad_branch:?} should be InvalidInput, got {err:?}"
        );
    }

    for bad_ref in ["--upload-pack=evil", "-f", "main..HEAD", "../main", "a\nb"] {
        let err =
            create_worktree(&fix.repo, &fix.worktree_root, "wt1", "feat/ok", bad_ref).unwrap_err();
        assert!(
            matches!(err, WorktreeError::InvalidInput(_)),
            "base_ref {bad_ref:?} should be InvalidInput, got {err:?}"
        );
    }
}

#[test]
fn rejects_path_traversal_ids_and_outside_root_deletion() {
    let fix = TempGitFixture::new("fw-wt-escape");

    for bad_id in [
        "../escape",
        "..\\escape",
        "..",
        ".",
        "-flag",
        "a/b",
        "a\\b",
        "CON",
        "nul",
        "",
        "wt.dot",
    ] {
        assert!(matches!(
            create_worktree(&fix.repo, &fix.worktree_root, bad_id, "feat/x", "main"),
            Err(WorktreeError::InvalidInput(_))
        ));
        assert!(matches!(
            remove_worktree(&fix.repo, &fix.worktree_root, bad_id),
            Err(WorktreeError::InvalidInput(_))
        ));
    }

    // A symlink/junction inside worktree_root pointing to an outside directory must be
    // rejected for both diff and teardown without touching the outside directory.
    let sentinel = fix.outside.join("keep.txt");
    fs::write(&sentinel, "do not delete").unwrap();
    let _redirect = RedirectGuard::new(fix.worktree_root.join("escape_link"), &fix.outside);

    let rm_err = remove_worktree(&fix.repo, &fix.worktree_root, "escape_link").unwrap_err();
    assert!(
        matches!(rm_err, WorktreeError::ForbiddenPath(_)),
        "expected ForbiddenPath for redirected target, got {rm_err:?}"
    );
    assert!(sentinel.is_file());

    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let diff_err = svc.diff("escape_link", None).unwrap_err();
    assert!(
        matches!(diff_err, WorktreeError::ForbiddenPath(_)),
        "expected ForbiddenPath for redirected diff target, got {diff_err:?}"
    );

    // An arbitrary non-worktree directory inside worktree_root cannot be deleted either.
    let plain_dir = fix.worktree_root.join("plain_dir");
    fs::create_dir(&plain_dir).unwrap();
    fs::write(plain_dir.join("file.txt"), "stay").unwrap();
    let plain_err = remove_worktree(&fix.repo, &fix.worktree_root, "plain_dir").unwrap_err();
    assert!(
        matches!(plain_err, WorktreeError::NotFound(_)),
        "expected NotFound for non-worktree dir, got {plain_err:?}"
    );
    assert!(plain_dir.join("file.txt").is_file());

    // Overlapping repo_path and worktree_root is forbidden.
    let nested_root = fix.repo.join("nested-wt");
    fs::create_dir(&nested_root).unwrap();
    let overlap_err =
        create_worktree(&fix.repo, &nested_root, "wt1", "feat/overlap", "main").unwrap_err();
    assert!(
        matches!(overlap_err, WorktreeError::ForbiddenPath(_)),
        "expected ForbiddenPath for overlapping root, got {overlap_err:?}"
    );
}

#[test]
fn default_config_is_disabled_and_unallowed_repo_is_rejected() {
    assert!(WorktreeConfig::default().build_service().unwrap().is_none());

    let fix = TempGitFixture::new("fw-wt-svc");
    let other_repo = fix.base.join("other-repo");
    fs::create_dir(&other_repo).unwrap();
    run_test_git(&other_repo, &["init", "-b", "main"]);
    run_test_git(&other_repo, &["config", "user.email", "t@example.com"]);
    run_test_git(&other_repo, &["config", "user.name", "T"]);
    fs::write(other_repo.join("a.txt"), "x\n").unwrap();
    run_test_git(&other_repo, &["add", "a.txt"]);
    run_test_git(&other_repo, &["commit", "-m", "init"]);

    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let err = svc
        .create("wt_other", "feat/other", Some("main"), Some(&other_repo))
        .unwrap_err();
    assert!(
        matches!(err, WorktreeError::ForbiddenPath(_)),
        "expected ForbiddenPath for unallowed repo, got {err:?}"
    );
}

#[test]
fn rejects_forbidden_and_relative_worktree_roots() {
    let fix = TempGitFixture::new("fw-wt-forbidden-root");

    // Relative root and parent traversal are rejected.
    assert!(matches!(
        validate_worktree_root(Path::new("relative/wt")),
        Err(WorktreeError::InvalidInput(_))
    ));
    assert!(matches!(
        validate_worktree_root(&fix.worktree_root.join("..").join("wt-root")),
        Err(WorktreeError::InvalidInput(_))
    ));

    // `.git` metadata directory is forbidden.
    assert!(matches!(
        validate_worktree_root(&fix.repo.join(".git")),
        Err(WorktreeError::ForbiddenPath(_))
    ));

    // Filesystem root and OS system directory are forbidden.
    #[cfg(windows)]
    let forbidden_dirs = [Path::new(r"C:\"), Path::new(r"C:\Windows")];
    #[cfg(not(windows))]
    let forbidden_dirs = [Path::new("/"), Path::new("/etc")];
    for dir in forbidden_dirs {
        if dir.exists() {
            assert!(
                matches!(
                    validate_worktree_root(dir),
                    Err(WorktreeError::ForbiddenPath(_))
                ),
                "expected ForbiddenPath for {}",
                dir.display()
            );
        }
    }
}

#[test]
fn remove_refuses_nested_symlink_or_reparse_point_fail_closed() {
    let fix = TempGitFixture::new("fw-wt-nested-reparse");
    let info = create_worktree(
        &fix.repo,
        &fix.worktree_root,
        "wt_nested",
        "feat/nested-link",
        "main",
    )
    .unwrap();
    let wt_path = PathBuf::from(&info.path);

    let sentinel = fix.outside.join("keep_nested.txt");
    fs::write(&sentinel, "do not delete").unwrap();

    let sub = wt_path.join("nested").join("deep");
    fs::create_dir_all(&sub).unwrap();
    let redirect = RedirectGuard::new(sub.join("escape_junction"), &fix.outside);

    // Both normal and --force teardown must refuse fail-closed with ForbiddenPath.
    let err_clean = remove_worktree(&fix.repo, &fix.worktree_root, "wt_nested").unwrap_err();
    assert!(
        matches!(err_clean, WorktreeError::ForbiddenPath(_)),
        "expected ForbiddenPath for nested reparse point, got {err_clean:?}"
    );
    let err_force =
        remove_worktree_with_options(&fix.repo, &fix.worktree_root, "wt_nested", true).unwrap_err();
    assert!(
        matches!(err_force, WorktreeError::ForbiddenPath(_)),
        "expected ForbiddenPath for nested reparse point with force, got {err_force:?}"
    );
    assert!(sentinel.is_file());
    assert!(wt_path.is_dir());

    // Also verify bounded walk depth and entry caps fail closed.
    let depth_err = verify_tree_no_reparse_bounded(&wt_path, 100, 1).unwrap_err();
    assert!(matches!(depth_err, WorktreeError::ForbiddenPath(_)));
    let entry_err = verify_tree_no_reparse_bounded(&wt_path, 1, 64).unwrap_err();
    assert!(matches!(entry_err, WorktreeError::ForbiddenPath(_)));

    // Once the nested redirect and untracked directory are removed, teardown succeeds cleanly.
    drop(redirect);
    fs::remove_dir_all(wt_path.join("nested")).unwrap();
    let removed = remove_worktree(&fix.repo, &fix.worktree_root, "wt_nested").unwrap();
    assert!(removed.removed);
    assert!(!wt_path.exists());
    assert!(verify_worktree_absent(&wt_path, "wt_nested").is_ok());

    // Post-remove residual directory check returns Conflict instead of reporting removed: true.
    let residual = fix.worktree_root.join("wt_residual");
    fs::create_dir(&residual).unwrap();
    fs::write(residual.join("leftover.txt"), "residual").unwrap();
    let residual_err = verify_worktree_absent(&residual, "wt_residual").unwrap_err();
    assert!(
        matches!(residual_err, WorktreeError::Conflict(_)),
        "expected Conflict on residual directory, got {residual_err:?}"
    );
}

#[test]
fn subdirectory_of_a_repository_is_rejected_at_startup() {
    let fix = TempGitFixture::new("fw-wt-subdir-root");
    let sub = fix.repo.join("sub");
    fs::create_dir(&sub).unwrap();

    assert!(matches!(
        WorktreeService::new(&fix.worktree_root, &sub),
        Err(WorktreeError::InvalidInput(_))
    ));
    let config = WorktreeConfig {
        worktree_root: Some(fix.worktree_root.clone()),
        default_repo: Some(sub.clone()),
        ..WorktreeConfig::default()
    };
    assert!(matches!(
        config.build_service(),
        Err(WorktreeError::InvalidInput(_))
    ));
    assert!(matches!(
        create_worktree(&sub, &fix.worktree_root, "wt_sub", "feat/sub", "HEAD"),
        Err(WorktreeError::InvalidInput(_))
    ));
    assert!(!fix.worktree_root.join("wt_sub").exists());

    // A plain directory outside any repository is rejected the same way.
    assert!(matches!(
        WorktreeService::new(&fix.worktree_root, &fix.outside),
        Err(WorktreeError::InvalidInput(_))
    ));
    // The repository root itself is accepted.
    assert!(WorktreeService::new(&fix.worktree_root, &fix.repo).is_ok());
}

#[test]
fn slot_refill_requires_an_allowlisted_orbis_origin() {
    let fix = TempGitFixture::new("refill-origin");
    let other = TempGitFixture::new("refill-other");
    run_test_git(&other.repo, &["remote", "add", "origin", "https://github.com/AriJaeKim/orbis.git"]);
    let multi = |default| WorktreeService::with_allowed_repos(
        &fix.worktree_root, vec![other.repo.clone(), fix.repo.clone()], default
    ).unwrap();
    let preferred = multi(Some(fix.repo.clone()));
    assert!(preferred.orbis_repo().is_none());
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    run_test_git(&fix.repo, &["remote", "add", "origin", "https://github.com/other/orbis"]);
    assert!(service.orbis_repo().is_none());
    run_test_git(&fix.repo, &["remote", "set-url", "origin", "https://github.com/AriJaeKim/orbis.git"]);
    assert!(multi(None).orbis_repo().is_none());
    assert_eq!(preferred.orbis_repo(), service.orbis_repo());
    assert_eq!(service.orbis_repo(), Some(service.project_paths()[0].as_path()));
}
