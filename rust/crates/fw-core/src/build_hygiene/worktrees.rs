use super::*;
use crate::child_env::{self, Child};
use std::process::{Command, Stdio};

const BASES: [&str; 4] = ["main", "master", "dev", "staging"];

fn git(path: &Path) -> Command {
    let mut cmd = child_env::command("git", Child::Tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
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

const GIT_READ_LIMIT_SECS: u64 = 15;

fn read(budget: &Budget<'_>, path: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    budget.check()?;
    capture(
        git(path).args(args),
        budget.deadline,
        Duration::from_secs(GIT_READ_LIMIT_SECS),
    )
}

pub(super) fn capture(cmd: &mut Command, deadline: Instant, max_wait: Duration) -> io::Result<Vec<u8>> {
    use std::{io::Read, sync::mpsc, thread};
    let deadline = deadline.min(Instant::now() + max_wait);
    if Instant::now() >= deadline {
        return Err(reject("sweep budget exhausted"));
    }
    let mut child = cmd.stdout(Stdio::piped()).spawn()?;
    let pipe = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    // Drain concurrently so a full pipe cannot block Git. A descendant
    // inheriting stdout must not extend the deadline either.
    let result = (|| {
        thread::Builder::new().spawn(move || {
            const MAX: u64 = 32 << 20;
            let mut data = Vec::new();
            let result = pipe.take(MAX + 1).read_to_end(&mut data).and_then(|n| {
                if n as u64 > MAX {
                    Err(reject("Git output too large"))
                } else {
                    Ok(data)
                }
            });
            let _ = tx.send(result);
        })?;
        let data = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| reject("Git inspection timed out"))??;
        loop {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    Ok(data)
                } else {
                    Err(reject("Git inspection failed"))
                };
            }
            if Instant::now() >= deadline {
                return Err(reject("Git inspection timed out"));
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

pub(super) fn pointer(path: &Path, prefix: &str, excluded_dirs: &[String]) -> io::Result<PathBuf> {
    let meta = checked(path, excluded_dirs)?;
    if !meta.is_file() || meta.len() > 32768 {
        return Err(reject("invalid Git pointer"));
    }
    let bytes = crate::storage::read_verified(path, 32768)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| reject("invalid Git pointer"))?;
    let path = PathBuf::from(
        text.trim_end()
            .strip_prefix(prefix)
            .ok_or_else(|| reject("invalid Git pointer"))?,
    );
    checked(&path, excluded_dirs)?;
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

pub(super) fn untracked_target(
    path: &Path,
    target: &Path,
    excluded_dirs: &[String],
    budget: &Budget<'_>,
) -> io::Result<()> {
    // A missing marker can hide a tracked target in an enclosing repository.
    // Require a checkout at the pool child and reject intervening repositories.
    checked(&path.join(".git"), excluded_dirs)?;
    let parent = target.parent().ok_or_else(|| reject("missing parent"))?;
    for dir in parent.ancestors().take_while(|dir| *dir != path) {
        match fs::symlink_metadata(dir.join(".git")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(reject("ambiguous nested repository")),
        }
    }
    let owner = read(budget, parent, &["rev-parse", "--show-toplevel"])?;
    let owner = std::str::from_utf8(owner.trim_ascii()).map_err(|_| reject("invalid Git root"))?;
    if Path::new(owner).canonicalize()? != path.canonicalize()? {
        return Err(reject("unexpected owning repository"));
    }
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| reject("invalid target"))?;
    if !read(budget, parent, &["ls-files", "--", "target", name])?.is_empty()
        || read(budget, parent, &["check-ignore", "-q", "--", "target/"]).is_err()
    {
        return Err(reject("target is tracked or not ignored"));
    }
    Ok(())
}

#[derive(PartialEq)]
struct Checkout {
    admin: PathBuf,
    main: PathBuf,
    branch: String,
    head: String,
    bytes: u64,
}

fn eligible(
    path: &Path,
    age: u64,
    excluded_dirs: &[String],
    budget: &Budget<'_>,
) -> io::Result<Checkout> {
    budget.check()?;
    let marker = path.join(".git");
    let admin = pointer(&marker, "gitdir: ", excluded_dirs)?;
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
    if !checked(&admin.join("commondir"), excluded_dirs)?.is_file()
        || pointer(&admin.join("gitdir"), "", excluded_dirs)?.canonicalize()?
            != marker.canonicalize()?
        || crate::storage::read_verified(&admin.join("commondir"), 32768)?.trim_ascii() != b"../.."
    {
        return Err(reject("registration mismatch"));
    }
    idle(&admin)?;
    for name in ["HEAD", "index", "logs/HEAD"] {
        match checked(&admin.join(name), excluded_dirs) {
            Ok(meta) if meta.is_file() => old_enough(&meta, age)?,
            Err(e) if name == "logs/HEAD" && e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(reject("invalid Git admin file")),
        }
    }
    let inventory = inspect(path, age, false, excluded_dirs, budget)?;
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
    let config = read(budget, path, &["config", "--name-only", "--list"])?;
    if String::from_utf8_lossy(&config)
        .lines()
        .any(|key| key.starts_with("filter.") || key == "core.worktree")
    {
        return Err(reject("custom filters or worktree"));
    }
    let mut merged = false;
    for base in BASES {
        if read(
            budget,
            path,
            &[
                "merge-base",
                "--is-ancestor",
                &head,
                &format!("refs/remotes/origin/{base}"),
            ],
        )
        .is_ok()
        {
            merged = true;
            break;
        }
        budget.check()?;
    }
    if !merged {
        return Err(reject("unpushed or unmerged HEAD"));
    }
    if read(budget, path, &["ls-files", "-v", "-z"])?
        .split(|&b| b == 0)
        .any(|line| !line.is_empty() && !line.starts_with(b"H "))
        || !read(
            budget,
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
    idle(&admin)?;
    if read(budget, path, &["rev-parse", "HEAD"])?.trim_ascii() != head.as_bytes()
        || read(budget, path, &["symbolic-ref", "--short", "HEAD"])?.trim_ascii()
            != branch.as_bytes()
    {
        return Err(reject("checkout changed"));
    }
    Ok(Checkout {
        main: main.to_owned(),
        admin,
        branch,
        head,
        bytes: inventory.bytes,
    })
}

pub(super) const INSUFFICIENT_WORKTREE_RESERVE: &str =
    "insufficient sweep time remaining for worktree removal";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorktreeClean {
    Done,
    DeferredForReserve,
}

pub(super) fn clean_old_worktrees(
    path: &Path,
    age: u64,
    excluded_dirs: &[String],
    budget: &Budget<'_>,
    report: &mut BuildHygieneReport,
) -> io::Result<WorktreeClean> {
    clean_old_worktrees_with(path, age, excluded_dirs, budget, report, capture)
}

pub(super) fn clean_old_worktrees_with(
    path: &Path,
    age: u64,
    excluded_dirs: &[String],
    budget: &Budget<'_>,
    report: &mut BuildHygieneReport,
    run_remove: impl FnOnce(&mut Command, Instant, Duration) -> io::Result<Vec<u8>>,
) -> io::Result<WorktreeClean> {
    let checkout = eligible(path, age, excluded_dirs, budget)?;
    if !report.dry_run {
        let has_remove_reserve = |report: &mut BuildHygieneReport| -> io::Result<bool> {
            budget.check()?;
            if budget.remaining() < budget.worktree_remove_reserve {
                report.budget_exhausted = true;
                report.skip(path, reject(INSUFFICIENT_WORKTREE_RESERVE));
                return Ok(false);
            }
            Ok(true)
        };
        if !has_remove_reserve(report)? {
            return Ok(WorktreeClean::DeferredForReserve);
        }
        if eligible(path, age, excluded_dirs, budget)? != checkout || budget.check().is_err() {
            return Err(reject("changed or stopped"));
        }
        if !has_remove_reserve(report)? {
            return Ok(WorktreeClean::DeferredForReserve);
        }
        #[cfg(windows)]
        {
            // Git can unlink individual files before discovering a process
            // whose current directory prevents removal of the checkout.
            let probe = sibling(path, "probe")?;
            fs::rename(path, &probe)?;
            if let Err(e) = fs::rename(&probe, path) {
                report.partial(&probe, e);
                return Ok(WorktreeClean::Done);
            }
        }
        if !has_remove_reserve(report)? {
            return Ok(WorktreeClean::DeferredForReserve);
        }
        // Once removal starts with sufficient reserve, let git worktree remove
        // finish under its own dedicated limit instead of killing it mid-flight
        // on the shared sweep deadline.
        let mut remove = git(&checkout.main);
        remove.args(["worktree", "remove", "--"]).arg(path);
        let remove_deadline = Instant::now() + budget.worktree_remove_limit;
        if let Err(error) = run_remove(&mut remove, remove_deadline, budget.worktree_remove_limit) {
            if eligible(path, age, excluded_dirs, budget).is_ok_and(|current| current == checkout) {
                return Err(error);
            }
            report.partial(path, error);
            return Ok(WorktreeClean::Done);
        }
    }
    report.record(path, checkout.bytes, false);
    Ok(WorktreeClean::Done)
}
