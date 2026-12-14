use super::*;

/// Tear down `<worktree_root>/<worktree_id>` cleanly via `git worktree remove`
/// (never force, never prune).
pub fn remove_worktree(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options(repo_path, worktree_root, worktree_id, false)
}

/// Tear down `<worktree_root>/<worktree_id>` via `git worktree remove`, allowing dirty files
/// only when explicitly requested by the caller after full containment verification.
pub fn remove_worktree_with_options(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    force: bool,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options_and_timeout(
        repo_path,
        worktree_root,
        worktree_id,
        force,
        None,
        DEFAULT_GIT_TIMEOUT,
    )
}

pub(in crate::worktrees) fn remove_worktree_with_options_and_timeout(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    force: bool,
    bridge_db: Option<&Path>,
    timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    validate_worktree_id(worktree_id)?;
    let canonical_root = validate_worktree_root(worktree_root)?;
    let canonical_repo = validate_repo_path(repo_path, &canonical_root)?;
    let candidate = canonical_root.join(worktree_id);
    verify_direct_child(&canonical_root, &candidate, worktree_id)?;

    with_lifecycle_workspace(&canonical_repo, &candidate, bridge_db, || {
        remove_worktree_locked(
            &canonical_repo,
            &canonical_root,
            &candidate,
            worktree_id,
            force,
            timeout,
        )
    })
}

pub(in crate::worktrees) fn remove_worktree_locked(
    canonical_repo: &Path,
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
    force: bool,
    timeout: Duration,
) -> Result<WorktreeRemoval, WorktreeError> {
    verify_repo_root(canonical_repo, timeout)?;

    let sym_meta = match fs::symlink_metadata(candidate) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(format!(
                "worktree '{worktree_id}' does not exist"
            )));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&sym_meta) {
        return Err(WorktreeError::ForbiddenPath(
            "worktree target is a symlink or reparse point".into(),
        ));
    }
    if !sym_meta.is_dir() {
        return Err(WorktreeError::InvalidInput(
            "worktree target is not a directory".into(),
        ));
    }

    let canonical_target = fs::canonicalize(candidate)?;
    verify_direct_child(canonical_root, &canonical_target, worktree_id)?;
    if canonical_target == canonical_repo {
        return Err(WorktreeError::ForbiddenPath(
            "refusing to remove primary repository".into(),
        ));
    }

    // Linked git worktrees always contain a regular `.git` file (not a `.git` directory or link).
    let dot_git = canonical_target.join(".git");
    let dot_git_meta = match fs::symlink_metadata(&dot_git) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(
                "target directory is not a linked git worktree".into(),
            ));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&dot_git_meta) || !dot_git_meta.is_file() {
        return Err(WorktreeError::ForbiddenPath(
            "target directory does not contain a regular linked-worktree .git file".into(),
        ));
    }

    // Confirm the target is actually registered as a linked worktree of `canonical_repo`
    // and resolve its authoritative metadata dir for the filter policy below.
    let wt_git_dir =
        resolve_registered_worktree_git_dir(canonical_repo, &canonical_target, timeout)?;

    // Refuse fail-closed if ANY nested symlink or NTFS reparse point exists anywhere inside.
    verify_tree_no_reparse_bounded(
        &canonical_target,
        MAX_REMOVE_WALK_ENTRIES,
        MAX_REMOVE_WALK_DEPTH,
    )?;

    // Preserve operator-owned ignored files unless the caller used the explicit force path.
    // Ownership is established above; inventory is read-only, bounded and redacted.
    if !force {
        check_ignored_untracked(&wt_git_dir, &canonical_target, timeout)?;
    }

    if wt_git_dir.join("modules").try_exists()?
        || canonical_target.join(".gitmodules").try_exists()?
    {
        return Err(WorktreeError::Conflict("submodule worktree".into()));
    }
    // Git sees a missing path after quarantine, so perform its dirty check first.
    if wt_git_dir.join("locked").try_exists()? || wt_git_dir.join("index.lock").try_exists()? {
        return Err(WorktreeError::Conflict("locked worktree".into()));
    }
    let mut drivers = BTreeSet::new();
    collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
    collect_filter_drivers(
        git_command_with_dirs(&wt_git_dir, &canonical_target),
        &mut drivers,
        timeout,
    )?;
    if !force {
        let mut status = git_command_with_dirs(&wt_git_dir, &canonical_target);
        neutralize_filter_drivers(&mut status, &drivers);
        status.args([
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ]);
        let out = run_git_bounded_with_timeout(
            status,
            MAX_COMMAND_STDOUT_BYTES,
            MAX_STDERR_BYTES,
            timeout,
        )?;
        if !out.status.success() || out.stdout_truncated || !out.stdout.is_empty() {
            return Err(WorktreeError::Conflict(
                "dirty or unreadable worktree".into(),
            ));
        }
    }
    quarantine(
        canonical_root,
        &canonical_target,
        worktree_id,
        false,
        &sym_meta,
    )?;
    verify_worktree_absent(candidate, worktree_id)?;
    // Unregister only this missing checkout. Never force removal of a replacement.
    let mut remove_cmd = git_command(canonical_repo);
    neutralize_filter_drivers(&mut remove_cmd, &drivers);
    remove_cmd.args(["worktree", "remove"]);
    remove_cmd.arg("--").arg(path_for_git(&canonical_target));
    let remove_out = run_git_bounded_with_timeout(
        remove_cmd,
        MAX_COMMAND_STDOUT_BYTES,
        MAX_STDERR_BYTES,
        timeout,
    )?;
    if !remove_out.status.success() {
        let msg = sanitized_stderr_bounded(&remove_out.stderr, remove_out.stderr_truncated);
        let lower = msg.to_ascii_lowercase();
        if lower.contains("modified or untracked")
            || lower.contains("is dirty")
            || lower.contains("cannot remove")
        {
            return Err(WorktreeError::Conflict(msg));
        }
        return Err(WorktreeError::GitFailed {
            code: remove_out.status.code(),
            message: msg,
        });
    }

    // Verify the worktree directory was completely removed; fail closed with Conflict on residuals.
    verify_worktree_absent(candidate, worktree_id)?;

    Ok(WorktreeRemoval {
        id: worktree_id.to_owned(),
        path: path_for_git(&canonical_target)
            .to_string_lossy()
            .into_owned(),
        repo_path: path_for_git(canonical_repo).to_string_lossy().into_owned(),
        removed: true,
    })
}

pub(in crate::worktrees) const QUARANTINE_PREFIX: &str = ".orbis-gc-deleting-";

/// Process-wide set of quarantine directories currently being deleted by a live owner.
fn in_flight() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static SET: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    SET.get_or_init(Default::default)
}

/// RAII registration of one quarantine path. Whoever holds it owns the deletion; a concurrent
/// manual removal or cleanup pass must skip the path instead of racing its file handles.
#[derive(Debug)]
pub(in crate::worktrees) struct QuarantineGuard(PathBuf);
impl QuarantineGuard {
    /// `None` when another owner already registered this path.
    pub(in crate::worktrees) fn acquire(path: &Path) -> Option<Self> {
        // Normalize the parent so `root` spellings (verbatim prefix, 8.3, links) share one key.
        let key = match (path.parent().map(fs::canonicalize), path.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => path.to_path_buf(),
        };
        let mut set = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        set.insert(key.clone()).then(|| Self(key))
    }
}
impl Drop for QuarantineGuard {
    fn drop(&mut self) {
        in_flight()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}
/// Orphans may only be unlinked empty. Never recurse through an untrusted name.
pub(in crate::worktrees) fn quarantine(
    root: &Path,
    target: &Path,
    id: &str,
    empty: bool,
    before: &fs::Metadata,
) -> Result<(), WorktreeError> {
    verify_direct_child(root, target, id)?;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("randomness unavailable"))?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    let name = format!(
        "{QUARANTINE_PREFIX}{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    let hidden = root.join(name);
    verify_dir_no_reparse(target)?;
    #[cfg(windows)]
    let _root_pin = pin_directory(root)?;
    let current = fs::symlink_metadata(target)?;
    if is_reparse_or_symlink(&current)
        || !current.is_dir()
        || before.modified()? != current.modified()?
    {
        return Err(io::Error::other("target changed").into());
    }
    if !before.is_dir() || is_reparse_or_symlink(before) || hidden.try_exists()? {
        return Err(io::Error::other("unsafe quarantine target").into());
    }
    crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
    // Never leave an empty-only orphan eligible for recursive recovery.
    if empty {
        #[cfg(unix)]
        return unix_remove(root, target, before, true);
        #[cfg(not(unix))]
        return Ok(fs::remove_dir(target)?);
    }
    // Register before the rename so a concurrent cleanup pass never resumes this directory;
    // the guard lives through `finish`.
    let _guard = QuarantineGuard::acquire(&hidden)
        .ok_or_else(|| WorktreeError::Conflict("quarantine in flight".into()))?;
    fs::rename(target, &hidden)?;
    verify_dir_no_reparse(&hidden)?;
    let after = fs::symlink_metadata(&hidden)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
            return Err(io::Error::other("directory replaced").into());
        }
    }
    #[cfg(windows)]
    if before.created()? != after.created()? {
        return Err(io::Error::other("directory replaced").into());
    }
    finish(root, hidden, &after)
}

pub(in crate::worktrees) fn resume_quarantine(root: &Path, id: &str) -> Result<(), WorktreeError> {
    let hidden = root.join(id);
    verify_direct_child(root, &hidden, id)?;
    // Another live owner (manual removal or a concurrent resume) is mid-delete: skip cleanly.
    let Some(_guard) = QuarantineGuard::acquire(&hidden) else {
        return Ok(());
    };
    #[cfg(windows)]
    let _root_pin = pin_directory(root)?;
    verify_dir_no_reparse(&hidden)?;
    // Note: `before` is read once, after the guard, and `finish` re-verifies every entry it
    // touches; a quarantined directory is already unregistered, so no idle/registry re-checks.
    let before = fs::symlink_metadata(&hidden)?;
    finish(root, hidden, &before)
}

#[cfg(unix)]
fn finish(root: &Path, hidden: PathBuf, before: &fs::Metadata) -> Result<(), WorktreeError> {
    unix_remove(root, &hidden, before, false)
}

#[cfg(not(unix))]
fn finish(_root: &Path, hidden: PathBuf, _before: &fs::Metadata) -> Result<(), WorktreeError> {
    #[cfg(windows)]
    let mut pins = Vec::new();
    let mut stack = vec![(hidden, false, 0)];
    let mut left = MAX_REMOVE_WALK_ENTRIES;
    while let Some((path, visited, depth)) = stack.pop() {
        crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
        verify_dir_no_reparse(path.parent().unwrap())?;
        let m = fs::symlink_metadata(&path)?;
        if is_reparse_or_symlink(&m) || depth > MAX_REMOVE_WALK_DEPTH {
            return Err(WorktreeError::ForbiddenPath(
                "unsafe quarantine entry".into(),
            ));
        }
        if m.is_file() && !visited {
            fs::remove_file(path)?
        } else if !m.is_dir() {
            return Err(io::Error::other("unexpected quarantine entry").into());
        } else if visited {
            #[cfg(windows)]
            drop(pins.pop());
            fs::remove_dir(path)?
        } else {
            #[cfg(windows)]
            pins.push(pin_directory(&path)?);
            let entries = fs::read_dir(&path)?;
            stack.push((path, true, depth));
            for e in entries {
                crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
                left = left
                    .checked_sub(1)
                    .ok_or_else(|| io::Error::other("walk limit"))?;
                stack.push((e?.path(), false, depth + 1));
            }
        }
    }
    Ok(())
}

// Keep ancestors open without FILE_SHARE_DELETE until their children are gone.
#[cfg(windows)]
fn pin_directory(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let m = file.metadata()?;
    if !m.is_dir() || is_reparse_or_symlink(&m) {
        return Err(io::Error::other("unsafe directory"));
    }
    Ok(file)
}

#[cfg(unix)]
fn unix_remove(
    root: &Path,
    target: &Path,
    before: &fs::Metadata,
    empty: bool,
) -> Result<(), WorktreeError> {
    use crate::unix_dir::{open, unlink, visit};
    use std::{ffi::OsStr, os::unix::fs::MetadataExt, path::Component};
    fn walk(
        parent: &fs::File,
        name: &OsStr,
        dir: &fs::File,
        depth: usize,
        left: &mut usize,
        empty: bool,
    ) -> Result<(), WorktreeError> {
        if !empty {
            visit(dir, |child, is_dir| -> Result<(), WorktreeError> {
                crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
                if depth >= MAX_REMOVE_WALK_DEPTH || *left == 0 {
                    return Err(io::Error::other("walk limit").into());
                }
                *left -= 1;
                if is_dir {
                    walk(dir, child, &open(dir, child)?, depth + 1, left, false)
                } else {
                    Ok(unlink(dir, child, false)?)
                }
            })?;
        }
        crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
        let pinned = dir.metadata()?;
        let current = open(parent, name)?.metadata()?;
        if (pinned.dev(), pinned.ino()) != (current.dev(), current.ino()) {
            return Err(io::Error::other("directory replaced").into());
        }
        Ok(unlink(parent, name, true)?)
    }
    let mut parent = fs::File::open("/")?;
    for part in root.components() {
        match part {
            Component::RootDir => (),
            Component::Normal(name) => parent = open(&parent, name)?,
            _ => return Err(io::Error::other("invalid root").into()),
        }
    }
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::other("missing child"))?;
    let dir = open(&parent, name)?;
    let current = dir.metadata()?;
    if (before.dev(), before.ino()) != (current.dev(), current.ino()) {
        return Err(io::Error::other("directory replaced").into());
    }
    walk(
        &parent,
        name,
        &dir,
        0,
        &mut { MAX_REMOVE_WALK_ENTRIES },
        empty,
    )
}
