use super::*;

struct Fixture {
    root: PathBuf,
    cfg: Config,
}

impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("orbis-hygiene-{:016x}", getrandom::u64().unwrap()));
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
    fn target(&self) -> PathBuf {
        let path = self.cfg.roots[0].join("project/rust/target");
        fs::create_dir_all(path.join("debug")).unwrap();
        let project = self.cfg.roots[0].join("project");
        run(&project, &["init", "-b", "main"]);
        fs::write(project.join(".gitignore"), "/rust/target/\n").unwrap();
        fs::write(path.with_file_name("Cargo.toml"), "").unwrap();
        fs::write(path.join("debug/.cargo-lock"), "").unwrap();
        fs::write(path.join("debug/output"), "artifact").unwrap();
        path
    }
    fn checkout(&self) -> PathBuf {
        let repo = self.root.join("repo");
        fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("source"), "original").unwrap();
        run(&repo, &["add", "source"]);
        run(&repo, &["commit", "-m", "base"]);
        run(&repo, &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
        let path = self.cfg.roots[0].join("topic");
        run(
            &repo,
            &["worktree", "add", "-b", "topic", path.to_str().unwrap()],
        );
        path
    }
    fn sweep(&self, scope: Scope, dry: bool) -> BuildHygieneReport {
        sweep(
            &self.cfg,
            scope,
            dry,
            |_| Some(100 * GIB),
            || false,
            |_| Some(()),
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run(dir: &Path, args: &[&str]) {
    let result = command("git")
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
fn dirty_pending_protected_and_unmerged_worktrees_survive() {
    let f = Fixture::new();
    let p = f.checkout();
    fs::write(p.join("source"), "change").unwrap();
    let check = |why: &str| {
        let report = f.sweep(Scope::Worktrees, false);
        assert!(
            p.exists() && report.skipped[0].reason.contains(why),
            "{report:?}"
        );
    };
    check("dirty");
    run(&p, &["restore", "source"]);
    let admin = worktrees::pointer(&p.join(".git"), "gitdir: ", &[]).unwrap();
    for marker in [
        "index.lock",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "MERGE_HEAD",
    ] {
        let file = admin.join(marker);
        fs::write(&file, "").unwrap();
        check("pending");
        fs::remove_file(file).unwrap();
    }
    run(&p, &["switch", "-c", "staging"]);
    check("protected");
    run(&p, &["switch", "topic"]);
    run(&p, &["commit", "--allow-empty", "-m", "unpublished"]);
    check("unmerged");
}

#[test]
fn age_then_preview_then_unregister_clean_checkout() {
    let mut f = Fixture::new();
    let p = f.checkout();
    f.cfg.worktree_min_age_minutes = 60;
    assert!(
        f.sweep(Scope::Worktrees, false)
            .removed_worktrees
            .is_empty()
    );
    f.cfg.worktree_min_age_minutes = 0;
    let preview = f.sweep(Scope::Worktrees, true);
    assert_eq!(preview.candidates, std::slice::from_ref(&p), "{preview:?}");
    assert!(p.exists() && preview.removed_worktrees.is_empty());
    let applied = f.sweep(Scope::Worktrees, false);
    assert_eq!(
        applied.removed_worktrees,
        std::slice::from_ref(&p),
        "{applied:?}"
    );
    assert!(!p.exists());
}

#[test]
fn active_lock_blocks_pressure_then_preview_and_apply() {
    let mut f = Fixture::new();
    let path = f.target();
    let lock = rust_targets::claim(&path.join("debug/.cargo-lock")).unwrap();
    let r = f.sweep(Scope::Targets, false);
    assert!(r.skipped[0].reason.contains("Cargo lock"), "{r:?}");
    drop(lock);
    f.cfg.target_min_age_minutes = 30;
    assert!(f.sweep(Scope::Targets, false).removed_targets.is_empty());
    let pressure = |dry| {
        sweep(
            &f.cfg,
            Scope::Targets,
            dry,
            |_| Some(GIB),
            || false,
            |_| Some(()),
        )
        .unwrap()
    };
    assert_eq!(pressure(true).candidates, std::slice::from_ref(&path));
    assert!(path.exists());
    let r = pressure(false);
    assert_eq!(r.removed_targets, std::slice::from_ref(&path), "{r:?}");
    assert_eq!(r.reclaimed_bytes, 8);
    assert!(!path.exists());
}

#[test]
fn reject_prohibited_and_overlapping_roots() {
    let mut f = Fixture::new();
    f.cfg = Config {
        roots: f.cfg.roots.clone(),
        excluded_dirs: vec!["vault-a".into(), "private-dir".into()],
        ..Default::default()
    };
    assert!(f.cfg.validate().is_ok());
    for name in ["Documents", "VAULT-A", "private-dir", "nested"] {
        let path = f.cfg.roots[0].join(name);
        fs::create_dir(&path).unwrap();
        if name == "Documents" {
            assert!(checked(&path, &[]).is_err());
        }
        f.cfg.roots.push(path);
        assert!(f.cfg.validate().is_err());
        f.cfg.roots.pop();
    }
    // Also reject a standalone configured excluded_dir outside the pool root.
    let standalone = f.root.join("Vault-A");
    fs::create_dir(&standalone).unwrap();
    let cfg = Config {
        roots: vec![standalone],
        excluded_dirs: vec!["vault-a".into()],
        ..Default::default()
    };
    assert!(cfg.validate().is_err());
}

#[test]
fn redirect_inside_target_and_in_ancestor_never_followed() {
    let f = Fixture::new();
    let target = f.target();
    let external = f.root.join("outside");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("keep"), "safe").unwrap();
    let link = target.join("junction");
    redirect(&link, &external);
    assert!(checked(&link.join("keep"), &[]).is_err());
    assert!(f.sweep(Scope::Targets, false).removed_targets.is_empty());
    assert!(target.exists() && external.join("keep").exists());
}

fn redirect(link: &Path, external: &Path) {
    #[cfg(windows)]
    assert!(
        command("cmd")
            .current_dir(link.parent().unwrap())
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link.file_name().unwrap())
            .arg(external)
            .status()
            .unwrap()
            .success()
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(external, link).unwrap();
}

fn command(exe: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut cmd = crate::child_env::command(exe, crate::child_env::Child::Tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    cmd.stdin(std::process::Stdio::null());
    cmd
}

#[test]
fn age_limits_reject_single_digit_minutes() {
    for key in [
        "worktree_min_age_minutes",
        "target_min_age_minutes",
        "low_disk_target_min_age_minutes",
    ] {
        let cfg: Config = serde_json::from_value(serde_json::json!({(key):9})).unwrap();
        assert!(cfg.validate().is_err());
    }
    assert!(Config::default().validate().is_ok());
}

#[test]
fn missing_owner_nested_and_tracked_outputs_survive() {
    let f = Fixture::new();
    let target = f.target();
    let project = f.cfg.roots[0].join("project");
    run(&project, &["add", "-f", "rust/target/debug/output"]);
    assert!(f.sweep(Scope::Targets, false).removed_targets.is_empty());
    fs::rename(project.join(".git"), project.join("metadata")).unwrap();
    assert!(f.sweep(Scope::Targets, false).removed_targets.is_empty());
    fs::rename(project.join("metadata"), project.join(".git")).unwrap();
    run(&project, &["rm", "--cached", "rust/target/debug/output"]);
    run(&project.join("rust"), &["init"]);
    let r = f.sweep(Scope::Targets, false);
    assert!(
        target.exists() && r.skipped[0].reason.contains("nested"),
        "{r:?}"
    );
}

#[test]
fn retry_interrupted_target_with_cargo_markers() {
    let f = Fixture::new();
    let target = f.target();
    let abandoned = sibling(&target, "retiring").unwrap();
    fs::rename(&target, &abandoned).unwrap();
    let unrelated = target.with_file_name(".orbis-retiring-1234");
    fs::create_dir(&unrelated).unwrap();
    let preview = f.sweep(Scope::Targets, true);
    assert_eq!(
        preview.candidates,
        std::slice::from_ref(&abandoned),
        "{preview:?}"
    );
    let result = f.sweep(Scope::Targets, false);
    assert_eq!(
        result.removed_targets,
        std::slice::from_ref(&abandoned),
        "{result:?}"
    );
    assert!(unrelated.exists() && !abandoned.exists());
}

#[test]
fn retirement_name_without_cargo_markers_never_authorizes_cleanup() {
    let f = Fixture::new();
    let target = f.target();
    let unrelated = sibling(&target, "retiring").unwrap();
    fs::rename(target, &unrelated).unwrap();
    fs::remove_file(unrelated.join("debug/.cargo-lock")).unwrap();
    for dry_run in [true, false] {
        let report = f.sweep(Scope::Targets, dry_run);
        assert!(report.candidates.is_empty() && report.removed_targets.is_empty());
        assert_eq!(report.skipped[0].path, unrelated);
        assert_eq!(report.skipped[0].reason, "unrecognized Cargo output");
        assert_eq!(
            fs::read(unrelated.join("debug/output")).unwrap(),
            b"artifact"
        );
    }
}

#[test]
fn estop_after_rename_restores_target() {
    let f = Fixture::new();
    let target = f.target();
    let result = sweep(
        &f.cfg,
        Scope::Targets,
        false,
        |_| None,
        || !target.exists(),
        |_| Some(()),
    )
    .unwrap();
    assert!(
        target.join("debug/output").exists() && result.skipped[0].reason.contains("stopped"),
        "{result:?}"
    );
}

#[test]
fn reservation_and_late_changes_protect_checkout() {
    let f = Fixture::new();
    let checkout = f.checkout();
    let report = sweep(
        &f.cfg,
        Scope::Worktrees,
        false,
        |_| None,
        || false,
        |_| None::<()>,
    )
    .unwrap();
    assert!(checkout.exists() && report.skipped[0].reason.contains("reserved"));
    let calls = std::cell::Cell::new(0);
    let report = sweep(
        &f.cfg,
        Scope::Worktrees,
        false,
        |_| None,
        || {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                fs::write(checkout.join("new-file"), "late").unwrap();
            }
            false
        },
        |_| Some(()),
    )
    .unwrap();
    assert!(
        checkout.join("new-file").exists() && report.skipped[0].reason.contains("dirty"),
        "{report:?}"
    );
}

#[cfg(windows)]
fn while_running(exe: &Path, cwd: &Path, check: impl FnOnce()) {
    let mut child = command(exe)
        .current_dir(cwd)
        .args(["/D", "/Q", "/C", "set /p waiting="])
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    assert!(child.try_wait().unwrap().is_none());
    check();
    assert!(child.try_wait().unwrap().is_none());
    drop(child.stdin.take());
    child.wait().unwrap();
}

#[cfg(windows)]
#[test]
fn process_cwd_preserves_every_checkout_file() {
    let f = Fixture::new();
    let p = f.checkout();
    while_running(Path::new("cmd.exe"), &p, || {
        let r = f.sweep(Scope::Worktrees, false);
        assert_eq!(r.skipped.len(), 1, "{r:?}");
        assert!(
            r.partially_removed.is_empty() && p.join(".git").exists() && p.join("source").exists()
        );
    });
}

#[cfg(windows)]
#[test]
fn running_image_prevents_retirement() {
    let f = Fixture::new();
    let target = f.target();
    let exe = target.join("debug/busy.EXE");
    fs::copy(std::env::var_os("ComSpec").unwrap(), &exe).unwrap();
    while_running(&exe, &f.root, || {
        let report = f.sweep(Scope::Targets, false);
        assert!(
            exe.exists() && report.skipped[0].reason.contains("executable"),
            "{report:?}"
        );
    });
}

#[cfg(windows)]
#[test]
fn failed_removal_is_partial_and_retried_after_release() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let f = Fixture::new();
    let target = f.target();
    let abandoned = sibling(&target, "retiring").unwrap();
    fs::rename(&target, &abandoned).unwrap();
    let busy = fs::OpenOptions::new()
        .read(true)
        // Allow Cargo lock checks but prevent the marker itself being deleted.
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(abandoned.join("debug/.cargo-lock"))
        .unwrap();
    let report = f.sweep(Scope::Targets, false);
    assert_eq!(report.partially_removed.len(), 1, "{report:?}");
    assert_eq!(report.partially_removed[0].path, abandoned);
    assert!(report.removed_targets.is_empty() && report.skipped.is_empty());
    drop(busy);
    let retry = f.sweep(Scope::Targets, false);
    assert_eq!(retry.removed_targets, [abandoned], "{retry:?}");
}

#[test]
fn fresh_branch_resets_idle_period_even_on_unchanged_files() {
    let mut f = Fixture::new();
    let p = f.checkout();
    let admin = worktrees::pointer(&p.join(".git"), "gitdir: ", &[]).unwrap();
    let old = SystemTime::now() - Duration::from_secs(3600);
    for path in [
        p.join("source"),
        p.join(".git"),
        p.clone(),
        admin.join("HEAD"),
        admin.join("index"),
        admin.join("logs/HEAD"),
    ] {
        let mut options = fs::File::options();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
            };
            options
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        #[cfg(not(windows))]
        options.read(true);
        options.open(path).unwrap().set_modified(old).unwrap();
    }
    f.cfg.worktree_min_age_minutes = 10;
    let before = f.sweep(Scope::Worktrees, true);
    assert_eq!(before.candidates, std::slice::from_ref(&p), "{before:?}");
    run(&p, &["switch", "-c", "fresh"]);
    let after = f.sweep(Scope::Worktrees, false);
    assert!(
        p.exists() && after.skipped[0].reason.contains("recent"),
        "{after:?}"
    );
}

#[test]
fn replacement_during_retirement_is_not_deleted() {
    let f = Fixture::new();
    let target = f.target();
    fs::rename(
        target.join("debug/.cargo-lock"),
        target.join(".rustc_info.json"),
    )
    .unwrap();
    let root = target.parent().unwrap();
    let moved = root.join("moved");
    let report = sweep(
        &f.cfg,
        Scope::Targets,
        false,
        |_| None,
        || {
            if !target.exists() && !moved.exists() {
                let retired = fs::read_dir(root)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path())
                    .find(|p| p.is_dir())
                    .unwrap();
                fs::rename(&retired, &moved).unwrap();
                fs::create_dir(&retired).unwrap();
                fs::write(retired.join("keep"), "untouched").unwrap();
            }
            false
        },
        |_| Some(()),
    )
    .unwrap();
    assert!(report.removed_targets.is_empty(), "{report:?}");
    assert!(moved.join("debug/output").exists());
    assert!(report.partially_removed[0].path.join("keep").exists());
}

#[test]
fn excluded_dirs_protect_direct_child_and_nested_directories_during_sweep() {
    // 1. Excluded direct child directory under a configured root (worktree + target)
    let mut f = Fixture::new();
    let repo = f.root.join("repo");
    fs::create_dir(&repo).unwrap();
    run(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("source"), "original").unwrap();
    run(&repo, &["add", "source"]);
    run(&repo, &["commit", "-m", "base"]);
    run(&repo, &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
    let excluded_child = f.cfg.roots[0].join("Vault-A");
    run(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "vault-branch",
            excluded_child.to_str().unwrap(),
        ],
    );
    f.cfg.excluded_dirs = vec!["vault-a".into()];
    let report = f.sweep(Scope::All, false);
    assert!(
        excluded_child.exists()
            && report.removed_worktrees.is_empty()
            && report.removed_targets.is_empty(),
        "{report:?}"
    );
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.path == excluded_child && s.reason.contains("prohibited path")),
        "{report:?}"
    );

    // 2. Excluded nested directory inside a candidate worktree and inside a Cargo target
    let mut f2 = Fixture::new();
    let checkout = f2.checkout();
    let nested_wt = checkout.join("Private-Dir");
    fs::create_dir(&nested_wt).unwrap();
    fs::write(nested_wt.join("keep.txt"), "safe").unwrap();
    run(&checkout, &["add", "Private-Dir/keep.txt"]);
    run(&checkout, &["commit", "-m", "add nested"]);
    run(
        &checkout,
        &["update-ref", "refs/remotes/origin/dev", "HEAD"],
    );

    let target = f2.target();
    let nested_target = target.join("Private-Dir");
    fs::create_dir(&nested_target).unwrap();
    fs::write(nested_target.join("keep.bin"), "safe").unwrap();

    f2.cfg.excluded_dirs = vec!["private-dir".into()];
    let report2 = f2.sweep(Scope::All, false);
    assert!(
        checkout.exists()
            && nested_wt.join("keep.txt").exists()
            && target.exists()
            && nested_target.join("keep.bin").exists()
            && report2.removed_worktrees.is_empty()
            && report2.removed_targets.is_empty(),
        "{report2:?}"
    );
    assert!(
        report2
            .skipped
            .iter()
            .any(|s| s.path == checkout && s.reason.contains("prohibited path")),
        "{report2:?}"
    );
    assert!(
        report2
            .skipped
            .iter()
            .any(|s| s.path == target && s.reason.contains("prohibited path")),
        "{report2:?}"
    );
}

#[test]
fn entry_and_time_budgets_stop_before_retirement() {
    let f = Fixture::new();
    let target = f.target();
    for i in 0..20 {
        fs::write(target.join(format!("file-{i}")), "keep").unwrap();
    }
    for (entries, duration) in [(5, Duration::from_secs(5)), (100, Duration::ZERO)] {
        let budget = Budget {
            left: Cell::new(entries),
            deadline: Instant::now() + duration,
            worktree_remove_reserve: Duration::from_secs(WORKTREE_REMOVE_RESERVE_SECS),
            worktree_remove_limit: Duration::from_secs(WORKTREE_REMOVE_LIMIT_SECS),
            stopped: &|| false,
        };
        let mut report = BuildHygieneReport::default();
        rust_targets::clean_old_rust_targets(
            &f.cfg.roots[0].join("project"),
            0,
            &[],
            &budget,
            &mut report,
        );
        assert!(budget.exhausted());
        assert!(report.removed_targets.is_empty() && report.partially_removed.is_empty());
        assert_eq!(fs::read_to_string(target.join("file-19")).unwrap(), "keep");
    }
}

#[test]
fn active_cargo_build_and_artifact_locks_protect_all_outputs() {
    let f = Fixture::new();
    let target = f.target();
    for name in [".cargo-build-lock", ".cargo-artifact-lock"] {
        let path = target.join("debug").join(name);
        fs::write(&path, "").unwrap();
        let _lock = rust_targets::claim(&path).unwrap();
        let report = f.sweep(Scope::All, false);
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.reason.contains("active Cargo lock"))
        );
        assert_eq!(
            fs::read_to_string(target.join("debug/output")).unwrap(),
            "artifact"
        );
    }
}

#[test]
fn redirect_at_project_parent_cannot_expose_another_target() {
    let f = Fixture::new();
    let target = f.target();
    let project = f.cfg.roots[0].join("project");
    let outside = f.root.join("outside");
    fs::rename(project.join("rust"), &outside).unwrap();
    redirect(&project.join("rust"), &outside);
    assert!(target.exists());
    let report = f.sweep(Scope::Targets, false);
    assert!(report.removed_targets.is_empty() && !report.skipped.is_empty());
    assert!(outside.join("target/debug/output").is_file());
}

#[test]
fn interrupted_retirement_keeps_nested_lock_until_payload_is_gone() {
    let f = Fixture::new();
    let target = f.target();
    let retired = sibling(&target, "retiring").unwrap();
    fs::rename(target, &retired).unwrap();
    let output = retired.join("debug/output");
    let report = sweep(
        &f.cfg,
        Scope::Targets,
        false,
        |_| None,
        || !output.exists(),
        |_| Some(()),
    )
    .unwrap();
    assert_eq!(report.partially_removed.len(), 1, "{report:?}");
    assert!(!output.exists());
    assert!(retired.join("debug/.cargo-lock").is_file());
    let retry = f.sweep(Scope::Targets, false);
    assert_eq!(retry.removed_targets, std::slice::from_ref(&retired));
    assert!(!retired.exists());
}

#[test]
fn git_read_linked_private_and_remote_refs_are_bounded() {
    let f = Fixture::new();
    let linked = f.checkout();
    let repo = crate::git_read::Repository::open(&linked).unwrap();
    let oid = repo.head().unwrap();
    for name in ["HEAD", "main", "refs/heads/topic"] {
        assert_eq!(repo.hot_commit(name), Some(oid.clone()), "{name}");
    }
    let admin = repo.git_dir();
    assert_ne!(
        admin.canonicalize().unwrap(),
        repo.common_dir().canonicalize().unwrap()
    );
    for name in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "refs/bisect/test",
        "refs/worktree/test",
        "refs/rewritten/test",
    ] {
        let path = admin.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("{oid}\n{}", " ".repeat(4096))).unwrap();
        assert_eq!(repo.hot_commit(name), None, "{name}");
    }
    let remote = repo.common_dir().join("refs/remotes/alias");
    fs::create_dir_all(&remote).unwrap();
    fs::write(remote.join("HEAD"), format!("{oid}\n{}", " ".repeat(4096))).unwrap();
    assert_eq!(repo.hot_commit("alias"), None);
    let outside = f.root.join("external");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("tip"), format!("{oid}\n")).unwrap();
    let link = admin.join("refs/worktree/redirect");
    redirect(&link, &outside);
    assert_eq!(repo.hot_commit("refs/worktree/redirect/tip"), None);
    assert_eq!(repo.hot_commit("refs/worktree/../heads/topic"), None);
    fs::write(admin.join("HEAD"), format!("{oid}\n{}", " ".repeat(4096))).unwrap();
    assert_eq!(repo.hot_commit("HEAD"), None);
}
