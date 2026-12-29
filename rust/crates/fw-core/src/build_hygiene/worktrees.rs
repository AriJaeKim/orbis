use super::*;
use crate::child_env::{self, Child};
use std::process::{Command, Stdio};

const BASES: [&str; 4] = ["main", "master", "dev", "staging"];

fn git(path: &Path) -> Command {
    let mut cmd = child_env::command("git", Child::Tool);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(key);
        }
    }
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-optional-locks",
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
        ])
        .arg(format!("core.hooksPath={null}"))
        .arg("-C")
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn read(path: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    let result = git(path).args(args).output()?;
    if !result.status.success() {
        return Err(reject("Git inspection failed"));
    }
    Ok(result.stdout)
}

pub(super) fn pointer(path: &Path, prefix: &str) -> io::Result<PathBuf> {
    let meta = checked(path)?;
    if !meta.is_file() || meta.len() > 32768 {
        return Err(reject("invalid Git pointer"));
    }
    let text = fs::read_to_string(path)?;
    let path = PathBuf::from(
        text.trim_end()
            .strip_prefix(prefix)
            .ok_or_else(|| reject("invalid Git pointer"))?,
    );
    checked(&path)?;
    Ok(path)
}

fn idle(admin: &Path) -> io::Result<()> {
    for name in [
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_START",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "index.lock",
        "HEAD.lock",
        "locked",
        "modules",
    ] {
        match fs::symlink_metadata(admin.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(reject("locked or pending Git operation")),
        }
    }
    Ok(())
}

pub(super) fn untracked_target(path: &Path, relative: &str) -> io::Result<()> {
    match checked(&path.join(".git")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(_) => (),
    }
    if !read(path, &["ls-files", "--", relative])?.is_empty()
        || !git(path)
            .args(["check-ignore", "-q", "--", relative])
            .status()?
            .success()
    {
        return Err(reject("target is tracked or not ignored"));
    }
    Ok(())
}

pub(super) fn clean_old_worktrees(
    path: &Path,
    age: u64,
    stopped: &impl Fn() -> bool,
    report: &mut BuildHygieneReport,
) -> io::Result<()> {
    let marker = path.join(".git");
    let admin = pointer(&marker, "gitdir: ")?;
    let Some(registry) = admin.parent().filter(|p| p.ends_with("worktrees")) else {
        return Err(reject("not a registered linked checkout"));
    };
    let common = registry
        .parent()
        .filter(|p| p.ends_with(".git"))
        .ok_or_else(|| reject("invalid registry"))?;
    let main = common
        .parent()
        .ok_or_else(|| reject("missing main checkout"))?;
    if !checked(&admin.join("commondir"))?.is_file()
        || pointer(&admin.join("gitdir"), "")?.canonicalize()? != marker.canonicalize()?
        || fs::read_to_string(admin.join("commondir"))?.trim() != "../.."
    {
        return Err(reject("registration mismatch"));
    }
    idle(&admin)?;
    let inventory = inspect(path, age, false)?;
    let repo =
        crate::git_read::Repository::open(path).ok_or_else(|| reject("cannot open checkout"))?;
    if repo.has_includes()
        || repo.git_dir().canonicalize()? != admin.canonicalize()?
        || repo.common_dir().canonicalize()? != common.canonicalize()?
    {
        return Err(reject("unexpected Git configuration"));
    }
    let branch = repo
        .branch()
        .ok_or_else(|| reject("detached or unknown branch"))?;
    if BASES.iter().any(|name| name.eq_ignore_ascii_case(&branch)) {
        return Err(reject("protected branch"));
    }
    let head = repo.head().ok_or_else(|| reject("missing HEAD"))?;
    drop(repo);
    let config = read(path, &["config", "--name-only", "--list"])?;
    if String::from_utf8_lossy(&config)
        .lines()
        .any(|key| key.starts_with("filter.") || key == "core.worktree")
    {
        return Err(reject("custom filters or worktree"));
    }
    let mut merged = false;
    for base in BASES {
        if git(path)
            .args([
                "merge-base",
                "--is-ancestor",
                &head,
                &format!("refs/remotes/origin/{base}"),
            ])
            .status()?
            .success()
        {
            merged = true;
            break;
        }
    }
    if !merged {
        return Err(reject("unpushed or unmerged HEAD"));
    }
    if read(path, &["ls-files", "-v", "-z"])?
        .split(|&b| b == 0)
        .any(|line| !line.is_empty() && !line.starts_with(b"H "))
        || !read(
            path,
            &[
                "status",
                "--porcelain",
                "--ignored",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        )?
        .is_empty()
    {
        return Err(reject("dirty, ignored or hidden files"));
    }
    if !report.dry_run {
        idle(&admin)?;
        if read(path, &["rev-parse", "HEAD"])?.trim_ascii() != head.as_bytes()
            || read(path, &["symbolic-ref", "--short", "HEAD"])?.trim_ascii() != branch.as_bytes()
            || stopped()
        {
            return Err(reject("changed or stopped"));
        }
        if !git(main)
            .args(["worktree", "remove", "--"])
            .arg(path)
            .status()?
            .success()
        {
            return Err(reject("Git refused worktree removal"));
        }
        // Git remove unregisters this checkout. Never expire other repositories'
        // absent or temporarily offline worktrees in the shared registry.
        report.record(path, inventory.bytes, false);
        if !git(main)
            .args(["worktree", "prune", "--expire=never"])
            .status()?
            .success()
        {
            return Err(reject("Git prune failed"));
        }
    } else {
        report.record(path, inventory.bytes, false);
    }
    Ok(())
}
