//! Git reference rules, canonical paths and worktree containment checks.

use super::{MAX_REF_LEN, WorktreeError};
use crate::{
    storage::{is_reparse_or_symlink, verify_dir_no_reparse},
    threads::validate_id,
};
use std::{
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
};

/// Validate a worktree identifier.
///
/// Reuses the crate's strict path-safe ID rules: 1..=64 ASCII characters starting with an
/// alphanumeric character, containing only `[A-Za-z0-9_-]`, and never matching a Windows
/// reserved device name. Rejects leading `-`, `.`, `..`, separators, and control chars.
pub fn validate_worktree_id(id: &str) -> Result<(), WorktreeError> {
    validate_id(id).map_err(|e| WorktreeError::InvalidInput(e.to_string()))
}

/// Validate a Git branch name (flag-injection proof and `git-check-ref-format`-safe).
pub fn validate_branch_name(branch: &str) -> Result<(), WorktreeError> {
    validate_git_ref(branch, false, "branch_name")
}

/// Validate a Git base ref / commit-ish (flag-injection proof; allows `HEAD`).
pub fn validate_base_ref(base_ref: &str) -> Result<(), WorktreeError> {
    validate_git_ref(base_ref, true, "base_ref")
}

pub(super) fn validate_git_ref(
    value: &str,
    allow_head: bool,
    label: &str,
) -> Result<(), WorktreeError> {
    if value.is_empty() || value.len() > MAX_REF_LEN {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must be 1..={MAX_REF_LEN} ASCII characters"
        )));
    }
    if value.starts_with('-') {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not start with '-'"
        )));
    }
    if value.starts_with('/')
        || value.ends_with('/')
        || value.starts_with('.')
        || value.ends_with('.')
    {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not start or end with '/' or '.'"
        )));
    }
    if value.contains("..") || value.contains("//") || value.contains("@{") || value == "@" {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} contains forbidden sequence"
        )));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} contains unsupported characters"
        )));
    }
    for segment in value.split('/') {
        if segment.is_empty()
            || segment.starts_with('.')
            || segment.ends_with('.')
            || segment.to_ascii_lowercase().ends_with(".lock")
        {
            return Err(WorktreeError::InvalidInput(format!(
                "{label} has invalid ref path component"
            )));
        }
    }
    if !allow_head && value.eq_ignore_ascii_case("HEAD") {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not be HEAD"
        )));
    }
    Ok(())
}

pub(super) fn path_for_git(canonical: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = canonical.to_str()
            && let Some(stripped) = s.strip_prefix(r"\\?\")
            && stripped.as_bytes().get(1) == Some(&b':')
        {
            return PathBuf::from(stripped);
        }
    }
    canonical.to_path_buf()
}

fn check_raw_path_shape(path: &Path, label: &str) -> Result<(), WorktreeError> {
    if path.as_os_str().is_empty() {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }
    if !path.is_absolute() {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must be an absolute path"
        )));
    }
    if let Some(s) = path.to_str()
        && s.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must not contain control characters"
        )));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(WorktreeError::InvalidInput(format!(
                "{label} must not contain parent traversal ('..')"
            )));
        }
    }
    Ok(())
}

fn is_forbidden_directory(canonical: &Path) -> bool {
    // Filesystem root (`/` or `C:\`).
    if canonical.parent().is_none() {
        return true;
    }

    // Never allow any `.git` metadata directory or descendant.
    for comp in canonical.components() {
        if let Component::Normal(name) = comp {
            let s = name.to_string_lossy();
            if s.eq_ignore_ascii_case(".git") {
                return true;
            }
        }
    }

    // Never allow exact user home root (subdirectories such as temp dirs are allowed).
    for home_key in ["HOME", "USERPROFILE"] {
        if let Some(raw_home) = std::env::var_os(home_key)
            && let Ok(canon_home) = fs::canonicalize(PathBuf::from(raw_home))
            && canonical == canon_home
        {
            return true;
        }
    }

    #[cfg(windows)]
    {
        let normalized = path_for_git(canonical)
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        let trimmed = normalized.trim_end_matches('\\');

        let mut forbidden_prefixes: Vec<String> = vec![
            r"c:\windows".into(),
            r"c:\program files".into(),
            r"c:\program files (x86)".into(),
            r"c:\programdata".into(),
            r"c:\system volume information".into(),
            r"c:\$recycle.bin".into(),
        ];
        for key in ["SYSTEMROOT", "WINDIR", "PROGRAMFILES", "PROGRAMDATA"] {
            if let Some(val) = std::env::var_os(key) {
                let p = PathBuf::from(val);
                let base = fs::canonicalize(&p).unwrap_or(p);
                let s = path_for_git(&base)
                    .to_string_lossy()
                    .replace('/', "\\")
                    .to_ascii_lowercase();
                let s = s.trim_end_matches('\\').to_owned();
                if !s.is_empty() {
                    forbidden_prefixes.push(s);
                }
            }
        }
        for prefix in &forbidden_prefixes {
            if trimmed == prefix
                || trimmed
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('\\'))
            {
                return true;
            }
        }
    }

    #[cfg(not(windows))]
    {
        const UNIX_FORBIDDEN: &[&str] = &[
            "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/boot", "/dev", "/proc", "/sys",
            "/root", "/System", "/Library",
        ];
        for prefix in UNIX_FORBIDDEN {
            let p = Path::new(prefix);
            if canonical == p || canonical.starts_with(p) {
                return true;
            }
        }
    }

    false
}

/// Validate an existing directory path: absolute, no `..`, no symlinks or NTFS reparse
/// points in itself or any ancestor, canonicalized, and never inside a forbidden directory.
pub(super) fn validate_existing_safe_dir(
    dir: &Path,
    label: &str,
) -> Result<PathBuf, WorktreeError> {
    check_raw_path_shape(dir, label)?;
    verify_dir_no_reparse(dir).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidData {
            WorktreeError::ForbiddenPath(format!("{label} is redirected or invalid: {err}"))
        } else {
            WorktreeError::Io(err)
        }
    })?;
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(WorktreeError::NotFound(format!("{label} does not exist")));
        }
        Err(err) => return Err(WorktreeError::Io(err)),
    };
    if is_reparse_or_symlink(&meta) {
        return Err(WorktreeError::ForbiddenPath(format!(
            "{label} must not be a symlink or reparse point"
        )));
    }
    if !meta.is_dir() {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must be a directory"
        )));
    }
    let canonical = fs::canonicalize(dir)?;
    if is_forbidden_directory(&canonical) {
        return Err(WorktreeError::ForbiddenPath(format!(
            "{label} is inside a forbidden directory"
        )));
    }
    Ok(canonical)
}

/// Validate and canonicalize a configured `worktree_root` directory.
pub fn validate_worktree_root(worktree_root: &Path) -> Result<PathBuf, WorktreeError> {
    validate_existing_safe_dir(worktree_root, "worktree_root")
}

pub(super) fn validate_removal_root(root: &Path) -> Result<PathBuf, WorktreeError> {
    super::cleanup::local(root)?;
    let canonical = validate_worktree_root(root)?;
    super::cleanup::local(&canonical)?;
    Ok(canonical)
}

pub(super) fn validate_repo_path(
    repo_path: &Path,
    canonical_worktree_root: &Path,
) -> Result<PathBuf, WorktreeError> {
    let canonical_repo = validate_existing_safe_dir(repo_path, "repo_path")?;
    if canonical_repo == canonical_worktree_root
        || canonical_worktree_root.starts_with(&canonical_repo)
        || canonical_repo.starts_with(canonical_worktree_root)
    {
        return Err(WorktreeError::ForbiddenPath(
            "worktree_root and repo_path must not overlap".into(),
        ));
    }
    Ok(canonical_repo)
}

pub(super) fn verify_direct_child(
    canonical_root: &Path,
    candidate: &Path,
    worktree_id: &str,
) -> Result<(), WorktreeError> {
    if candidate.starts_with(canonical_root)
        && candidate.parent() == Some(canonical_root)
        && candidate.file_name() == Some(OsStr::new(worktree_id))
    {
        Ok(())
    } else {
        Err(WorktreeError::ForbiddenPath(
            "worktree path is not a direct child of worktree_root".into(),
        ))
    }
}

pub(super) fn verify_worktree_absent(
    candidate: &Path,
    worktree_id: &str,
) -> Result<(), WorktreeError> {
    match fs::symlink_metadata(candidate) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(WorktreeError::Conflict(format!(
            "worktree '{worktree_id}' still has residual directory or files after removal"
        ))),
        Err(err) => Err(WorktreeError::Io(err)),
    }
}

pub(super) fn verify_tree_no_reparse_bounded(
    root: &Path,
    max_entries: usize,
    max_depth: usize,
    force: bool,
) -> Result<(), WorktreeError> {
    let root_meta = fs::symlink_metadata(root)?;
    if is_reparse_or_symlink(&root_meta) {
        return Err(WorktreeError::ForbiddenPath(
            "worktree root entry is a symlink or reparse point".into(),
        ));
    }
    if !root_meta.is_dir() {
        return Err(WorktreeError::InvalidInput(
            "worktree target is not a directory".into(),
        ));
    }

    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut entries_seen = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        #[cfg(unix)]
        {
            let parent = dir
                .parent()
                .ok_or_else(|| io::Error::other("missing directory parent"))?;
            crate::unix_dir::same_mount(
                &crate::unix_dir::probe(parent)?,
                &crate::unix_dir::probe(&dir)?,
            )?;
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            entries_seen += 1;
            if entries_seen > max_entries {
                return Err(WorktreeError::ForbiddenPath(format!(
                    "worktree exceeds maximum safe entry count ({max_entries})"
                )));
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_reparse_or_symlink(&meta) {
                return Err(WorktreeError::ForbiddenPath(
                    "worktree contains a symlink or reparse point".into(),
                ));
            }
            // The linked checkout's own .git file is at depth one.
            if !force && depth > 0 && entry.file_name().eq_ignore_ascii_case(".git") {
                return Err(WorktreeError::Conflict("nested Git metadata".into()));
            }
            if meta.is_dir() {
                if depth >= max_depth {
                    return Err(WorktreeError::ForbiddenPath(format!(
                        "worktree exceeds maximum safe directory depth ({max_depth})"
                    )));
                }
                stack.push((path, depth + 1));
            }
        }
    }

    Ok(())
}
