use crate::storage::{
    invalid, is_reparse_or_symlink, verify_dir_no_reparse, verify_file_no_reparse,
};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

pub(crate) fn default_home_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home))
}

pub(crate) fn has_parent_dir_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

/// Validate a configured static web-host file path fail-closed: non-empty, no `..`,
/// no symlink/reparse point along any ancestor or the file itself, and regular file.
pub(crate) fn validate_regular_file_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty file path"));
    }
    if has_parent_dir_component(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "parent traversal is forbidden",
        ));
    }
    verify_file_no_reparse(path)
}

/// Validate a configured web-host directory path fail-closed: non-empty, no `..`,
/// existing directory with no symlink/reparse point along any ancestor or target.
pub(crate) fn validate_dir_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty directory path"));
    }
    if has_parent_dir_component(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "parent traversal is forbidden",
        ));
    }
    verify_dir_no_reparse(path)?;
    let meta = fs::symlink_metadata(path)?;
    if is_reparse_or_symlink(&meta) {
        return Err(invalid("redirected directory"));
    }
    if !meta.is_dir() {
        return Err(invalid("expected directory"));
    }
    Ok(())
}
