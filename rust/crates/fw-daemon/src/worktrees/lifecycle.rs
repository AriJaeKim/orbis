//! Registered worktree metadata, creation and teardown under workspace leases.

#[cfg(test)]
use super::IGNORED_SCAN_OVERRIDE;
use super::git::{
    collect_filter_drivers, git_command, git_command_with_dirs, neutralize_filter_drivers,
    registered_worktree_head, resolve_repo_common_git_dir, run_git_bounded_with_timeout,
    verify_repo_root,
};
use super::redaction::sanitized_stderr_bounded;
use super::validation::{
    path_for_git, validate_base_ref, validate_branch_name, validate_repo_path,
    validate_worktree_id, validate_worktree_root, verify_direct_child,
    verify_tree_no_reparse_bounded, verify_worktree_absent,
};
use super::{
    DEFAULT_GIT_TIMEOUT, MAX_COMMAND_STDOUT_BYTES, MAX_IGNORED_INVENTORY_BYTES,
    MAX_REMOVE_WALK_DEPTH, MAX_REMOVE_WALK_ENTRIES, MAX_REV_PARSE_PATH_BYTES, MAX_STDERR_BYTES,
    WorktreeError, WorktreeInfo, WorktreeRemoval,
};
use crate::{
    storage::{is_reparse_or_symlink, verify_dir_no_reparse},
    workspace_lease::{GLOBAL_COORDINATOR, ReservationKind},
};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Counts complete NUL-terminated paths returned by `git ls-files -z`.
pub(super) fn ignored_untracked_count(
    bytes: &[u8],
    truncated: bool,
) -> Result<usize, WorktreeError> {
    if truncated || (!bytes.is_empty() && bytes.last() != Some(&0)) {
        return Err(WorktreeError::IgnoredInventoryIncomplete);
    }
    Ok(bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .count())
}

/// Lists ignored, untracked paths with a hard output cap and the caller's Git deadline.
/// The bytes never leave this module; only a count or a fixed redacted error is returned.
fn check_ignored_untracked(
    wt_git_dir: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<(), WorktreeError> {
    #[cfg(test)]
    if let Some(mode) = IGNORED_SCAN_OVERRIDE.with(std::cell::Cell::get) {
        return match mode {
            1 => ignored_untracked_count(b"partial", true).map(|_| ()),
            2 => Err(WorktreeError::IgnoredInventoryIncomplete),
            _ => unreachable!("invalid ignored scan test mode"),
        };
    }
    let mut cmd = git_command_with_dirs(wt_git_dir, canonical_target);
    cmd.args([
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
    ]);
    let out =
        run_git_bounded_with_timeout(cmd, MAX_IGNORED_INVENTORY_BYTES, MAX_STDERR_BYTES, timeout)
            .map_err(|_| WorktreeError::IgnoredInventoryIncomplete)?;
    if !out.status.success() {
        return Err(WorktreeError::IgnoredInventoryIncomplete);
    }
    let count = ignored_untracked_count(&out.stdout, out.stdout_truncated)?;
    if count > 0 {
        return Err(WorktreeError::IgnoredUntrackedFiles { count });
    }
    Ok(())
}

pub(super) fn resolve_registered_worktree_git_dir(
    canonical_repo: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    if registered_worktree_head(canonical_repo, canonical_target, timeout)?.is_none() {
        return Err(WorktreeError::NotFound(
            "target is not a registered linked worktree of repo_path".into(),
        ));
    }

    registered_worktree_metadata(canonical_repo, canonical_target, timeout)
}

pub(super) fn registered_worktree_metadata(
    canonical_repo: &Path,
    canonical_target: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    let common_git_dir = resolve_repo_common_git_dir(canonical_repo, timeout)?;
    let worktrees_meta_dir = common_git_dir.join("worktrees");
    verify_dir_no_reparse(&worktrees_meta_dir).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidData {
            WorktreeError::ForbiddenPath(format!(
                "repo worktrees metadata dir is redirected: {err}"
            ))
        } else {
            WorktreeError::Io(err)
        }
    })?;
    let canonical_worktrees_meta = match fs::canonicalize(&worktrees_meta_dir) {
        Ok(p) => p,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(
                "worktree metadata directory does not exist in owning repo".into(),
            ));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };

    for entry in fs::read_dir(&canonical_worktrees_meta)? {
        let entry = entry?;
        let entry_path = entry.path();
        let entry_meta = fs::symlink_metadata(&entry_path)?;
        if is_reparse_or_symlink(&entry_meta) || !entry_meta.is_dir() {
            continue;
        }
        let gitdir_file = entry_path.join("gitdir");
        let gitdir_meta = match fs::symlink_metadata(&gitdir_file) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if is_reparse_or_symlink(&gitdir_meta)
            || !gitdir_meta.is_file()
            || gitdir_meta.len() > MAX_REV_PARSE_PATH_BYTES as u64
        {
            continue;
        }
        let Ok(raw_gitdir) = fs::read_to_string(&gitdir_file) else {
            continue;
        };
        let trimmed = raw_gitdir.trim();
        if trimmed.is_empty() {
            continue;
        }
        let wt_gitfile = {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                entry_path.join(p)
            }
        };
        if wt_gitfile.file_name() != Some(OsStr::new(".git")) {
            continue;
        }
        let Some(wt_dir) = wt_gitfile.parent() else {
            continue;
        };
        let Ok(canon_wt_dir) = fs::canonicalize(wt_dir) else {
            continue;
        };
        if canon_wt_dir == canonical_target {
            let canonical_entry = fs::canonicalize(&entry_path)?;
            if canonical_entry.parent() != Some(canonical_worktrees_meta.as_path()) {
                return Err(WorktreeError::ForbiddenPath(
                    "worktree gitdir escaped owning repo metadata directory".into(),
                ));
            }
            return Ok(canonical_entry);
        }
    }

    Err(WorktreeError::NotFound(
        "registered worktree gitdir not found in owning repo".into(),
    ))
}

/// Create a linked Git worktree at `<worktree_root>/<worktree_id>` on a new branch
/// `branch_name` starting from `base_ref`.
pub fn create_worktree(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: &str,
) -> Result<WorktreeInfo, WorktreeError> {
    create_worktree_with_timeout(
        repo_path,
        worktree_root,
        worktree_id,
        branch_name,
        base_ref,
        None,
        DEFAULT_GIT_TIMEOUT,
    )
}

pub(super) fn create_worktree_with_timeout(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: &str,
    bridge_db: Option<&Path>,
    timeout: Duration,
) -> Result<WorktreeInfo, WorktreeError> {
    validate_worktree_id(worktree_id)?;
    validate_branch_name(branch_name)?;
    validate_base_ref(base_ref)?;

    let canonical_root = validate_worktree_root(worktree_root)?;
    let canonical_repo = validate_repo_path(repo_path, &canonical_root)?;
    let candidate = canonical_root.join(worktree_id);
    verify_direct_child(&canonical_root, &candidate, worktree_id)?;

    with_lifecycle_workspace(&canonical_repo, &candidate, bridge_db, || {
        create_worktree_locked(
            &canonical_repo,
            &canonical_root,
            &candidate,
            worktree_id,
            branch_name,
            base_ref,
            timeout,
        )
    })
}

// Reserve the checkout before leasing the owning repo. All lifecycle callers
// use this order, and the diff-cache mutex is never held while waiting.
fn with_lifecycle_workspace<R>(
    repo: &Path,
    target: &Path,
    bridge_db: Option<&Path>,
    mutate: impl FnOnce() -> Result<R, WorktreeError>,
) -> Result<R, WorktreeError> {
    let _guard = GLOBAL_COORDINATOR
        .reserve_paths(&[repo, target], ReservationKind::Restore, true)
        .ok_or_else(|| WorktreeError::Conflict("checkout in use by delegate".into()))?;
    let _leases = GLOBAL_COORDINATOR.acquire_pair(repo, target);
    if let Some(db) = bridge_db {
        // Git updates shared metadata under the leases above, but only changes files in target.
        crate::t3_integration::check_idle(db, target, "", &["worktree"])
            .map_err(|reason| WorktreeError::Conflict(reason.into()))?;
    }
    mutate()
}

fn create_worktree_locked(
    canonical_repo: &Path,
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
    branch_name: &str,
    base_ref: &str,
    timeout: Duration,
) -> Result<WorktreeInfo, WorktreeError> {
    verify_repo_root(canonical_repo, timeout)?;

    match fs::symlink_metadata(candidate) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) {
                return Err(WorktreeError::ForbiddenPath(
                    "worktree target is a symlink or reparse point".into(),
                ));
            }
            return Err(WorktreeError::AlreadyExists(format!(
                "worktree '{worktree_id}' already exists"
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(WorktreeError::Io(err)),
    }

    // Verify base_ref resolves to a commit before attempting worktree creation.
    let mut verify_cmd = git_command(canonical_repo);
    verify_cmd.args([
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{base_ref}^{{commit}}"),
    ]);
    let verify_out = run_git_bounded_with_timeout(verify_cmd, 1024, MAX_STDERR_BYTES, timeout)?;
    if !verify_out.status.success() {
        return Err(WorktreeError::InvalidInput(
            "base_ref does not resolve to a commit".into(),
        ));
    }

    // Phase 1: register the worktree without checking files out, with every content filter
    // visible from the owning repository disabled.
    let mut drivers = BTreeSet::new();
    collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
    let mut add_cmd = git_command(canonical_repo);
    neutralize_filter_drivers(&mut add_cmd, &drivers);
    add_cmd
        .args(["worktree", "add", "--no-checkout", "-b", branch_name, "--"])
        .arg(path_for_git(candidate))
        .arg(base_ref);
    let add_out =
        run_git_bounded_with_timeout(add_cmd, MAX_COMMAND_STDOUT_BYTES, MAX_STDERR_BYTES, timeout)?;
    if !add_out.status.success() {
        let msg = sanitized_stderr_bounded(&add_out.stderr, add_out.stderr_truncated);
        let lower = msg.to_ascii_lowercase();
        if lower.contains("already exists") || lower.contains("already checked out") {
            return Err(WorktreeError::Conflict(msg));
        }
        return Err(WorktreeError::GitFailed {
            code: add_out.status.code(),
            message: msg,
        });
    }

    let post_meta = fs::symlink_metadata(candidate)?;
    if is_reparse_or_symlink(&post_meta) || !post_meta.is_dir() {
        return Err(WorktreeError::ForbiddenPath(
            "created worktree path failed containment check".into(),
        ));
    }
    let canonical_target = fs::canonicalize(candidate)?;
    verify_direct_child(canonical_root, &canonical_target, worktree_id)?;

    let wt_git_dir =
        resolve_registered_worktree_git_dir(canonical_repo, &canonical_target, timeout)?;

    // Phase 2: config that only applies inside the new worktree (`includeIf "gitdir:..."`,
    // worktree config) is visible only now, so collect again in the worktree's own context
    // and populate the files with the union of drivers disabled.
    collect_filter_drivers(
        git_command_with_dirs(&wt_git_dir, &canonical_target),
        &mut drivers,
        timeout,
    )?;
    let mut checkout_cmd = git_command_with_dirs(&wt_git_dir, &canonical_target);
    neutralize_filter_drivers(&mut checkout_cmd, &drivers);
    checkout_cmd.args([
        "reset",
        "--hard",
        "--no-recurse-submodules",
        "--quiet",
        "HEAD",
    ]);
    let checkout_out = run_git_bounded_with_timeout(
        checkout_cmd,
        MAX_COMMAND_STDOUT_BYTES,
        MAX_STDERR_BYTES,
        timeout,
    )?;
    if !checkout_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: checkout_out.status.code(),
            message: sanitized_stderr_bounded(&checkout_out.stderr, checkout_out.stderr_truncated),
        });
    }

    let mut head_cmd = git_command_with_dirs(&wt_git_dir, &canonical_target);
    head_cmd.args(["rev-parse", "HEAD"]);
    let head_out = run_git_bounded_with_timeout(head_cmd, 256, MAX_STDERR_BYTES, timeout)?;
    if !head_out.status.success() {
        return Err(WorktreeError::GitFailed {
            code: head_out.status.code(),
            message: sanitized_stderr_bounded(&head_out.stderr, head_out.stderr_truncated),
        });
    }
    let head_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_owned();
    if head_sha.is_empty() || !head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(WorktreeError::GitFailed {
            code: head_out.status.code(),
            message: "unexpected HEAD SHA output from git".into(),
        });
    }

    Ok(WorktreeInfo {
        id: worktree_id.to_owned(),
        path: path_for_git(&canonical_target)
            .to_string_lossy()
            .into_owned(),
        repo_path: path_for_git(canonical_repo).to_string_lossy().into_owned(),
        branch: branch_name.to_owned(),
        head_sha,
    })
}

/// Tear down `<worktree_root>/<worktree_id>` cleanly via `git worktree remove`
/// (never `--force`; never pruning; never arbitrary recursive deletion).
pub fn remove_worktree(
    repo_path: &Path,
    worktree_root: &Path,
    worktree_id: &str,
) -> Result<WorktreeRemoval, WorktreeError> {
    remove_worktree_with_options(repo_path, worktree_root, worktree_id, false)
}

/// Tear down `<worktree_root>/<worktree_id>` via `git worktree remove`, passing `--force`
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

pub(super) fn remove_worktree_with_options_and_timeout(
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

fn remove_worktree_locked(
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

    // `worktree remove` runs `git status` inside the worktree to refuse dirty trees, which
    // may run clean filters: disable drivers from both the repo and the worktree context.
    let mut drivers = BTreeSet::new();
    collect_filter_drivers(git_command(canonical_repo), &mut drivers, timeout)?;
    collect_filter_drivers(
        git_command_with_dirs(&wt_git_dir, &canonical_target),
        &mut drivers,
        timeout,
    )?;
    let mut remove_cmd = git_command(canonical_repo);
    neutralize_filter_drivers(&mut remove_cmd, &drivers);
    remove_cmd.args(["worktree", "remove"]);
    if force {
        remove_cmd.arg("--force");
    }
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
