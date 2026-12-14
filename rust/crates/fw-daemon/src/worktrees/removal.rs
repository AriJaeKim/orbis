use super::*;
use crate::tokens::{FileIdentity, file_identity};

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
    let canonical_root = crate::worktrees::validation::validate_removal_root(worktree_root)?;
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

    let identity = Directory::capture(candidate)?;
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
        force,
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
        crate::worktrees::git::check_removal_index(
            &wt_git_dir,
            &canonical_target,
            &drivers,
            timeout,
        )?;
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
        Some(&wt_git_dir),
        &identity,
    )?;
    unregister(canonical_repo, candidate, worktree_id, &drivers, timeout)?;

    Ok(WorktreeRemoval {
        id: worktree_id.to_owned(),
        path: path_for_git(&canonical_target)
            .to_string_lossy()
            .into_owned(),
        repo_path: path_for_git(canonical_repo).to_string_lossy().into_owned(),
        removed: true,
    })
}

pub(in crate::worktrees) fn unregister(
    canonical_repo: &Path,
    candidate: &Path,
    worktree_id: &str,
    drivers: &BTreeSet<String>,
    timeout: Duration,
) -> Result<(), WorktreeError> {
    verify_worktree_absent(candidate, worktree_id)?;
    // Unregister only this missing checkout. Never force removal of a replacement.
    let mut remove_cmd = git_command(canonical_repo);
    neutralize_filter_drivers(&mut remove_cmd, drivers);
    remove_cmd.args(["worktree", "remove"]);
    remove_cmd.arg("--").arg(path_for_git(candidate));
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

    verify_worktree_absent(candidate, worktree_id)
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
#[derive(PartialEq)]
pub(in crate::worktrees) struct Directory {
    identity: FileIdentity,
    modified: std::time::SystemTime,
}

impl Directory {
    pub(in crate::worktrees) fn capture(path: &Path) -> io::Result<Self> {
        verify_dir_no_reparse(path)?;
        #[cfg(windows)]
        let file = pin_directory(path)?;
        #[cfg(not(windows))]
        let file = fs::File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            return Err(io::Error::other("unsafe directory"));
        }
        Ok(Self {
            identity: identity_of(&file)?,
            modified: meta.modified()?,
        })
    }
}

fn identity_of(file: &fs::File) -> io::Result<FileIdentity> {
    file_identity(file, &file.metadata()?).ok_or_else(|| io::Error::other("missing directory ID"))
}

// Keep authority outside the checkout, in its own Git registration. Git retires
// the record when it unregisters this checkout, including after recovery.
pub(in crate::worktrees) const RECORD: &str = "orbis-quarantine.json";

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(in crate::worktrees) struct Record {
    pub(in crate::worktrees) original: PathBuf,
    pub(in crate::worktrees) hidden: PathBuf,
    pub(in crate::worktrees) admin: PathBuf,
    identity: FileIdentity,
}

impl Record {
    pub(in crate::worktrees) fn write(
        admin: &Path,
        original: &Path,
        hidden: &Path,
        before: &Directory,
    ) -> io::Result<()> {
        let record = Self {
            original: original.into(),
            hidden: hidden.into(),
            admin: admin.into(),
            identity: before.identity,
        };
        crate::storage::atomic(
            &admin.join(RECORD),
            &serde_json::to_vec(&record).map_err(io::Error::other)?,
            None,
        )
    }
    pub(in crate::worktrees) fn pin_hidden(&self) -> io::Result<fs::File> {
        verify_dir_no_reparse(&self.hidden)?;
        #[cfg(windows)]
        let file = pin_directory(&self.hidden)?;
        #[cfg(not(windows))]
        let file = fs::File::open(&self.hidden)?;
        if !file.metadata()?.is_dir() || identity_of(&file)? != self.identity {
            return Err(io::Error::other("directory replaced"));
        }
        Ok(file)
    }
    pub(in crate::worktrees) fn read(admin: &Path) -> io::Result<Self> {
        let bytes = crate::storage::read(&admin.join(RECORD), 16384)?;
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }
}

/// Orphans may only be unlinked empty. Never recurse through an untrusted name.
pub(in crate::worktrees) fn quarantine(
    root: &Path,
    target: &Path,
    id: &str,
    admin: Option<&Path>,
    before: &Directory,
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
    if &Directory::capture(target)? != before || hidden.try_exists()? {
        return Err(io::Error::other("target changed").into());
    }
    crate::worktrees::cleanup::remaining(Duration::from_secs(1))?;
    let Some(admin) = admin else {
        #[cfg(unix)]
        return unix_remove(root, target, before.identity, true);
        #[cfg(not(unix))]
        return Ok(fs::remove_dir(target)?);
    };
    // Register before the rename so a concurrent cleanup pass never resumes this directory;
    // the guard lives through `finish`.
    let _guard = QuarantineGuard::acquire(&hidden)
        .ok_or_else(|| WorktreeError::Conflict("quarantine in flight".into()))?;
    Record::write(admin, target, &hidden, before)?;
    fs::rename(target, &hidden)?;
    finish(root, &hidden, before.identity)
}

pub(in crate::worktrees) fn resume_quarantine(
    root: &Path,
    record: &Record,
) -> Result<(), WorktreeError> {
    #[cfg(windows)]
    let _root_pin = pin_directory(root)?;
    if Record::read(&record.admin)? != *record {
        return Err(io::Error::other("quarantine registration changed").into());
    }
    finish(root, &record.hidden, record.identity)
}

#[cfg(unix)]
fn finish(root: &Path, hidden: &Path, before: FileIdentity) -> Result<(), WorktreeError> {
    unix_remove(root, hidden, before, false)
}

#[cfg(not(unix))]
fn finish(_root: &Path, hidden: &Path, before: FileIdentity) -> Result<(), WorktreeError> {
    #[cfg(not(windows))]
    return Err(io::Error::other("unsupported directory identity").into());
    let hidden = hidden.to_path_buf();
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
        if depth == 0 && !m.is_dir() {
            return Err(io::Error::other("directory replaced").into());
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
            {
                let pinned = pin_directory(&path)?;
                if depth == 0 && identity_of(&pinned)? != before {
                    return Err(io::Error::other("directory replaced").into());
                }
                pins.push(pinned);
            }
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
    before: FileIdentity,
    empty: bool,
) -> Result<(), WorktreeError> {
    use crate::unix_dir::{open, open_ancestor, unlink, visit};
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
            Component::Normal(name) => parent = open_ancestor(&parent, name)?,
            _ => return Err(io::Error::other("invalid root").into()),
        }
    }
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::other("missing child"))?;
    let dir = open(&parent, name)?;
    if identity_of(&dir)? != before {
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
