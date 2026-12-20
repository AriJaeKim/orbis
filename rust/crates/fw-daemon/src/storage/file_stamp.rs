//! A cheap hint for bounded caches only. Never use it to authorize a write.
use std::{fs, path::Path, time::SystemTime};

#[derive(Debug, PartialEq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || super::is_reparse_or_symlink(&meta) {
        return None;
    }
    Some(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok()?,
        created: meta.created().ok(),
    })
}
