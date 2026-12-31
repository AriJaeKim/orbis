//! Shell-free Git commands, bounded subprocess I/O, filter controls and registry parsing.

use super::git_command_base;
use super::redaction::sanitized_stderr_bounded;
use super::validation::path_for_git;
#[cfg(test)]
use super::{DEFAULT_GIT_TIMEOUT, LIST_BYTES_OVERRIDE, WORKTREE_LIST_LAUNCHES};
use super::{
    FILTER_DRIVER_KEY_PATTERN, FILTER_DRIVER_NEUTRALIZERS, GIT_CONFIG_NO_MATCH_EXIT,
    GIT_WAIT_POLL_INTERVAL, MAX_FILTER_CONFIG_BYTES, MAX_FILTER_DRIVERS, MAX_LIST_BYTES,
    MAX_REV_PARSE_PATH_BYTES, MAX_STDERR_BYTES, PIPE_CHUNK_BYTES, WorktreeError,
};
use crate::storage::verify_dir_no_reparse;
use fw_core::git_read::Repository;
use fw_meters::ChildGuard;
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(super) struct GitOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stdout_truncated: bool,
    pub(super) stderr: Vec<u8>,
    pub(super) stderr_truncated: bool,
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut buf = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; PIPE_CHUNK_BYTES];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < max_bytes {
                    let room = max_bytes - buf.len();
                    if n <= room {
                        buf.extend_from_slice(&chunk[..n]);
                    } else {
                        buf.extend_from_slice(&chunk[..room]);
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok((buf, truncated))
}

pub(super) fn git_command(cwd: &Path) -> Command {
    let mut cmd = git_command_base();
    cmd.arg("-C").arg(path_for_git(cwd));
    cmd
}

pub(super) fn git_command_with_dirs(git_dir: &Path, work_tree: &Path) -> Command {
    let mut cmd = git_command_base();
    cmd.arg("--git-dir")
        .arg(path_for_git(git_dir))
        .arg("--work-tree")
        .arg(path_for_git(work_tree))
        .arg("-C")
        .arg(path_for_git(work_tree));
    cmd
}

pub(super) fn removal_command(dir: &Path, target: &Path) -> Command {
    let mut cmd = git_command_with_dirs(dir, target);
    cmd.env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    cmd
}

pub(super) fn removal_probe(
    dir: &Path,
    target: &Path,
    drivers: &BTreeSet<String>,
    timeout: Duration,
    args: &[&str],
) -> Result<String, WorktreeError> {
    let mut cmd = removal_command(dir, target);
    neutralize_filter_drivers(&mut cmd, drivers);
    cmd.arg("--no-replace-objects").args(args);
    let out = run_git_bounded_with_timeout(cmd, MAX_LIST_BYTES, MAX_STDERR_BYTES, timeout)?;
    if !out.status.success() || out.stdout_truncated {
        return Err(WorktreeError::LimitExceeded(
            "removal probe incomplete".into(),
        ));
    }
    String::from_utf8(out.stdout)
        .map_err(|_| WorktreeError::InvalidInput("invalid Git output".into()))
}

pub(super) fn check_removal_index(
    dir: &Path,
    target: &Path,
    drivers: &BTreeSet<String>,
    timeout: Duration,
) -> Result<(), WorktreeError> {
    let index = removal_probe(
        dir,
        target,
        drivers,
        timeout,
        &["ls-files", "-v", "--stage", "-z"],
    )?;
    // With -v, assume-unchanged tags are lowercase and skip-worktree uses S.
    if index.split_terminator('\0').any(|entry| {
        !entry.starts_with("H ")
            || entry.starts_with("H 160000 ")
            || entry.ends_with("\t.gitmodules")
    }) {
        return Err(WorktreeError::Conflict("unsafe worktree index".into()));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn run_git_bounded(
    cmd: Command,
    max_stdout: usize,
    max_stderr: usize,
) -> Result<GitOutput, WorktreeError> {
    run_git_bounded_with_timeout(cmd, max_stdout, max_stderr, DEFAULT_GIT_TIMEOUT)
}

/// Reads one child pipe on its own thread so a stuck pipe can never block the caller past
/// the deadline; the receiver yields the bounded bytes once the pipe reaches EOF.
fn spawn_pipe_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    max_bytes: usize,
) -> mpsc::Receiver<io::Result<(Vec<u8>, bool)>> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let out = pipe
            .map(|pipe| read_bounded(pipe, max_bytes))
            .ok_or_else(|| io::Error::other("missing pipe"))
            .and_then(|out| out);
        let _ = tx.send(out);
    });
    rx
}

pub(super) fn git_timed_out(timeout: Duration) -> WorktreeError {
    WorktreeError::TimedOut(format!(
        "git subprocess exceeded {}ms deadline",
        timeout.as_millis()
    ))
}

/// Waits for a pipe reader until the shared deadline. A reader that died without sending
/// fails the probe; one still blocked at the deadline is a timeout.
fn recv_pipe_until(
    rx: &mpsc::Receiver<io::Result<(Vec<u8>, bool)>>,
    deadline: Instant,
    timeout: Duration,
) -> Result<(Vec<u8>, bool), WorktreeError> {
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(out) => out.map_err(WorktreeError::Io),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(io::Error::other("pipe disconnected").into())
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(git_timed_out(timeout)),
    }
}

/// Runs `cmd` under ONE end-to-end deadline that covers the process, its whole process
/// tree and the draining of both pipes.
///
/// The child is spawned in its own tree (Windows Job Object / Unix process group). Once the
/// direct child exits, any descendant still alive is a stray (Git waits for the helpers it
/// needs), so the tree is terminated before draining: a grandchild holding a pipe open can
/// neither stall the reader nor keep running after the call returns. On timeout the whole
/// tree is terminated, not just the direct child.
pub(super) fn run_git_bounded_with_timeout(
    mut cmd: Command,
    max_stdout: usize,
    max_stderr: usize,
    timeout: Duration,
) -> Result<GitOutput, WorktreeError> {
    let timeout = super::cleanup::remaining(timeout)?;
    let deadline = Instant::now() + timeout;
    #[cfg(test)]
    super::GIT_SPAWNS.with(|count| count.set(count.get() + 1));
    let mut guard =
        ChildGuard::spawn_in_tree(&mut cmd).map_err(|err| WorktreeError::GitFailed {
            code: None,
            message: format!("failed to spawn git: {err}"),
        })?;

    let stdout_rx = spawn_pipe_reader(guard.child_mut().stdout.take(), max_stdout);
    let stderr_rx = spawn_pipe_reader(guard.child_mut().stderr.take(), max_stderr);

    let status = loop {
        match guard.child_mut().try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    guard.terminate_tree();
                    return Err(git_timed_out(timeout));
                }
                let remaining = deadline.saturating_duration_since(now);
                thread::sleep(GIT_WAIT_POLL_INTERVAL.min(remaining));
            }
            Err(err) => {
                guard.terminate_tree();
                return Err(WorktreeError::Io(err));
            }
        }
    };
    // The direct child is done; kill leftover descendants so their pipe handles close.
    guard.terminate_tree();

    let (stdout, stdout_truncated) = recv_pipe_until(&stdout_rx, deadline, timeout)?;
    let (stderr, stderr_truncated) = recv_pipe_until(&stderr_rx, deadline, timeout)?;

    Ok(GitOutput {
        status,
        stdout,
        stdout_truncated,
        stderr,
        stderr_truncated,
    })
}

/// Requires `canonical_repo` to be exactly the top level of a non-bare Git work tree.
///
/// An ordinary subdirectory would otherwise silently authorize its enclosing repository,
/// so the configured path must equal `git rev-parse --show-toplevel` after canonicalizing.
pub(super) fn verify_repo_root(
    canonical_repo: &Path,
    timeout: Duration,
) -> Result<(), WorktreeError> {
    let not_root =
        || WorktreeError::InvalidInput("repo_path must be the root of a git work tree".into());
    let start = Instant::now();
    if canonical_repo.as_os_str().len() >= MAX_REV_PARSE_PATH_BYTES {
        return Err(not_root());
    }
    if Repository::open(canonical_repo).is_none() {
        let top = git_path(canonical_repo, "--show-toplevel", start, timeout)?;
        if top.canonicalize().ok().as_deref() != Some(canonical_repo) {
            return Err(not_root());
        }
    }
    if start.elapsed() >= timeout {
        return Err(git_timed_out(timeout));
    }
    Ok(())
}

/// The marker and exact root checks prevent parent discovery from authorizing
/// a subdirectory when gix cannot open a repository (for example, reftable).
fn git_path(
    root: &Path,
    option: &str,
    start: Instant,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    let invalid = || WorktreeError::InvalidInput("invalid repository path".into());
    let marker = root.join(".git").symlink_metadata().map_err(|_| invalid())?;
    if crate::storage::is_reparse_or_symlink(&marker) || (!marker.is_file() && !marker.is_dir()) {
        return Err(invalid());
    }
    let mut cmd = git_command(root);
    if option != "--show-toplevel" {
        cmd.arg("--git-dir=.git");
    }
    cmd.env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["rev-parse", "--path-format=absolute", option]);
    let out = run_git_bounded_with_timeout(
        cmd,
        MAX_REV_PARSE_PATH_BYTES,
        MAX_STDERR_BYTES,
        timeout.checked_sub(start.elapsed()).ok_or_else(|| git_timed_out(timeout))?,
    )?;
    let raw = std::str::from_utf8(&out.stdout).map_err(|_| invalid())?.trim_end_matches(['\r','\n']);
    let path = PathBuf::from(raw);
    if !out.status.success() || out.stdout_truncated || !path.is_absolute() || raw.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(path)
}

fn max_list_bytes() -> usize {
    #[cfg(test)]
    if let Some(cap) = LIST_BYTES_OVERRIDE.with(std::cell::Cell::get) {
        return cap;
    }
    MAX_LIST_BYTES
}

/// Parses `git worktree list --porcelain -z`: every field ends in NUL and every record ends
/// with an extra NUL (an empty field). Returns the raw paths and refs of records whose
/// terminator was seen. When the output was cut at the byte cap, a partial trailing record
/// (and a path field cut mid-way) is dropped, never guessed at.
pub(super) fn parse_worktree_list_z(
    bytes: &[u8],
    truncated: bool,
) -> Vec<(PathBuf, String, Option<String>)> {
    let mut records = Vec::new();
    let mut pending: Option<(PathBuf, String, Option<String>)> = None;
    let mut fields: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
    // The segment after the last NUL is unterminated: empty for complete output, a cut
    // field otherwise. Only NUL-terminated fields are trusted.
    fields.pop();
    for field in fields {
        if field.is_empty() {
            records.extend(pending.take());
        } else if let Some(raw) = field.strip_prefix(b"worktree ") {
            pending = Some((
                PathBuf::from(String::from_utf8_lossy(raw).into_owned()),
                String::new(),
                None,
            ));
        } else if let (Some(raw), Some((_, head, _))) = (field.strip_prefix(b"HEAD "), &mut pending)
            && let Ok(raw) = std::str::from_utf8(raw)
        {
            head.push_str(raw);
        } else if let (Some(raw), Some((_, _, branch))) =
            (field.strip_prefix(b"branch refs/heads/"), &mut pending)
        {
            *branch = std::str::from_utf8(raw).ok().map(str::to_owned);
        }
    }
    if !truncated {
        records.extend(pending);
    }
    records
}

pub(super) struct Registry {
    pub(super) stdout: Vec<u8>,
    pub(super) stdout_truncated: bool,
}

pub(super) fn read_worktree_registry(
    canonical_repo: &Path,
    timeout: Duration,
) -> Result<Registry, WorktreeError> {
    let cap = max_list_bytes();
    #[cfg(test)]
    WORKTREE_LIST_LAUNCHES.with(|count| count.set(count.get() + 1));
    let deadline = Instant::now() + timeout;
    let data = Repository::open(canonical_repo).filter(|repo| !repo.has_includes()).and_then(|repo| repo.worktrees(cap, deadline));
    if Instant::now() >= deadline {
        return Err(git_timed_out(timeout));
    }
    let (stdout, stdout_truncated) = if let Some(data) = data {
        data
    } else {
        // Pin the marker so Git cannot discover an enclosing repository.
        let mut cmd = removal_command(&canonical_repo.join(".git"), canonical_repo);
        cmd.args(["worktree", "list", "--porcelain", "-z"]);
        let out = run_git_bounded_with_timeout(
            cmd, cap, MAX_STDERR_BYTES, deadline.saturating_duration_since(Instant::now()),
        )?;
        if !out.status.success() {
            return Err(WorktreeError::GitFailed {
                code: out.status.code(),
                message: "cannot read worktree registry".into(),
            });
        }
        (out.stdout, out.stdout_truncated)
    };
    Ok(Registry { stdout, stdout_truncated })
}

/// The resolved HEAD of a registered linked (non-primary) worktree. A listing cut at
/// the cap without the target returns `LimitExceeded`; an empty HEAD still confirms membership.
pub(super) fn registered_worktree_head(
    canonical_repo: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<Option<String>, WorktreeError> {
    let out = read_worktree_registry(canonical_repo, timeout)?;
    let found = parse_worktree_list_z(&out.stdout, out.stdout_truncated)
        .into_iter()
        .find_map(|(raw, head, _)| {
            let wt = fs::canonicalize(raw).ok()?;
            (wt == canonical_target && wt != canonical_repo).then_some(head)
        });
    if found.is_none() && out.stdout_truncated {
        let cap = max_list_bytes();
        return Err(WorktreeError::LimitExceeded(format!(
            "git worktree list exceeded {cap} bytes before membership was confirmed"
        )));
    }
    Ok(found)
}

/// Lists the names of every content-filter driver (`filter.<driver>.*`) visible to `cmd`'s
/// repository context into `drivers`. Global and system config are already excluded by
/// [`git_command_base`], so this sees repository, worktree and included config.
pub(super) fn collect_filter_drivers(
    mut cmd: Command,
    drivers: &mut BTreeSet<String>,
    timeout: Duration,
) -> Result<(), WorktreeError> {
    cmd.args([
        "config",
        "--name-only",
        "-z",
        "--get-regexp",
        FILTER_DRIVER_KEY_PATTERN,
    ]);
    let out =
        run_git_bounded_with_timeout(cmd, MAX_FILTER_CONFIG_BYTES, MAX_STDERR_BYTES, timeout)?;
    if !out.status.success() {
        if out.status.code() == Some(GIT_CONFIG_NO_MATCH_EXIT) && out.stdout.is_empty() {
            return Ok(());
        }
        return Err(WorktreeError::GitFailed {
            code: out.status.code(),
            message: sanitized_stderr_bounded(&out.stderr, out.stderr_truncated),
        });
    }
    if out.stdout_truncated {
        return Err(WorktreeError::LimitExceeded(format!(
            "content filter config exceeded {MAX_FILTER_CONFIG_BYTES} bytes"
        )));
    }
    for key in out.stdout.split(|b| *b == 0).filter(|key| !key.is_empty()) {
        drivers.insert(parse_filter_driver_key(key)?);
        if drivers.len() > MAX_FILTER_DRIVERS {
            return Err(WorktreeError::LimitExceeded(format!(
                "repository defines more than {MAX_FILTER_DRIVERS} content filter drivers"
            )));
        }
    }
    Ok(())
}

/// Extracts `<driver>` from `filter.<driver>.<var>`. Git splits a key at its first and last
/// dot, so a driver name may itself contain dots. Names that cannot be passed back safely
/// as a `-c` override fail closed.
pub(super) fn parse_filter_driver_key(key: &[u8]) -> Result<String, WorktreeError> {
    let refuse = || {
        WorktreeError::ForbiddenPath(
            "repository defines a content filter driver that cannot be disabled".into(),
        )
    };
    let key = std::str::from_utf8(key).map_err(|_| refuse())?;
    let (driver, _var) = key
        .strip_prefix("filter.")
        .and_then(|rest| rest.rsplit_once('.'))
        .ok_or_else(refuse)?;
    if driver.is_empty() || driver.contains('=') || driver.chars().any(char::is_control) {
        return Err(refuse());
    }
    Ok(driver.to_owned())
}

/// Policy: repository-configured content filters never run. Every listed driver gets
/// command-line overrides that blank its `clean`/`smudge`/`process` commands and clear
/// `required`; `-c` also reaches Git's own child processes via `GIT_CONFIG_PARAMETERS`.
/// Files therefore check out and compare as their committed blobs (for example Git LFS
/// pointers stay pointers).
pub(super) fn neutralize_filter_drivers(cmd: &mut Command, drivers: &BTreeSet<String>) {
    for driver in drivers {
        for (var, value) in FILTER_DRIVER_NEUTRALIZERS {
            cmd.arg("-c").arg(format!("filter.{driver}.{var}={value}"));
        }
    }
}

pub(super) fn resolve_repo_common_git_dir(
    canonical_repo: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    resolve_repo_git_dir(canonical_repo, "--git-common-dir", timeout)
}

pub(super) fn resolve_repo_git_dir(
    canonical_repo: &Path,
    option: &str,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    let start = Instant::now();
    if !matches!(option, "--git-common-dir" | "--absolute-git-dir") {
        return Err(WorktreeError::InvalidInput("unknown repository directory".into()));
    }
    let joined = match Repository::open(canonical_repo) {
        Some(repo) if option == "--git-common-dir" => repo.common_dir().to_owned(),
        Some(repo) => repo.git_dir().to_owned(),
        None => git_path(canonical_repo, option, start, timeout)?,
    };
    if start.elapsed() >= timeout {
        return Err(git_timed_out(timeout));
    }
    if joined.as_os_str().len() >= MAX_REV_PARSE_PATH_BYTES {
        return Err(WorktreeError::LimitExceeded("oversized Git directory path".into()));
    }
    verify_dir_no_reparse(&joined).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidData {
            WorktreeError::ForbiddenPath(format!("repo git common dir is redirected: {err}"))
        } else {
            WorktreeError::Io(err)
        }
    })?;
    Ok(fs::canonicalize(joined)?)
}

#[test]
fn pipe_failure_is_not_eof() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("broken"))
        }
    }
    assert!(read_bounded(Broken, 8).is_err());
}
