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
        sweep(&self.cfg, scope, dry, |_| Some(100 * GIB), || false).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run(dir: &Path, args: &[&str]) {
    let result = crate::child_env::command("git", crate::child_env::Child::Tool)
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
    let admin = worktrees::pointer(&p.join(".git"), "gitdir: ").unwrap();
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
    assert_eq!(preview.candidates, [p.clone()], "{preview:?}");
    assert!(p.exists() && preview.removed_worktrees.is_empty());
    let applied = f.sweep(Scope::Worktrees, false);
    assert_eq!(applied.removed_worktrees, [p.clone()], "{applied:?}");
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
    let pressure = |dry| sweep(&f.cfg, Scope::Targets, dry, |_| Some(GIB), || false).unwrap();
    assert_eq!(pressure(true).candidates, [path.clone()]);
    assert!(path.exists());
    let r = pressure(false);
    assert_eq!(r.removed_targets, [path.clone()], "{r:?}");
    assert_eq!(r.reclaimed_bytes, 8);
    assert!(!path.exists());
}

#[test]
fn reject_prohibited_and_overlapping_roots() {
    let mut f = Fixture::new();
    for name in [
        "Ariex",
        "HEAVYPLAYTOYS",
        "asdf",
        "Other",
        "Documents",
        "nested",
    ] {
        let path = f.cfg.roots[0].join(name);
        fs::create_dir(&path).unwrap();
        if name != "nested" {
            assert!(checked(&path).is_err());
        }
        f.cfg.roots.push(path);
        assert!(f.cfg.validate().is_err());
        f.cfg.roots.pop();
    }
}

#[test]
fn redirect_inside_target_and_in_ancestor_never_followed() {
    let f = Fixture::new();
    let target = f.target();
    let external = f.root.join("outside");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("keep"), "safe").unwrap();
    let link = target.join("junction");
    #[cfg(windows)]
    assert!(
        crate::child_env::command("cmd", crate::child_env::Child::Tool)
            .current_dir(&target)
            .args(["/D", "/C", "mklink", "/J", "junction"])
            .arg(&external)
            .status()
            .unwrap()
            .success()
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(&external, &link).unwrap();
    assert!(checked(&link.join("keep")).is_err());
    assert!(f.sweep(Scope::Targets, false).removed_targets.is_empty());
    assert!(target.exists() && external.join("keep").exists());
}
