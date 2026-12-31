//! A cheap hint for bounded caches only. Never use it to authorize a write.
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

/// A second write inside one file-system tick can leave a stamp unchanged, so
/// a stamp proves nothing until the file has been quiet for this long.
const SETTLED_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

impl FileStamp {
    /// `None` for anything but a regular, non-redirected file.
    pub(crate) fn from_metadata(meta: &fs::Metadata) -> Option<Self> {
        if !meta.is_file() || super::is_reparse_or_symlink(meta) {
            return None;
        }
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            created: meta.created().ok(),
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether the file was already quiet at `now`, which must be read before the stamp.
    pub(crate) fn settled(&self, now: SystemTime) -> bool {
        quiet(self.modified, now)
    }
}

fn quiet(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age >= SETTLED_AFTER)
}

/// Last time an entry of `dir` was added, removed or replaced, once that is
/// settled at `now`. Writing into an existing file does not move it.
pub(crate) fn dir_stamp(dir: &Path, now: SystemTime) -> Option<SystemTime> {
    let modified = fs::symlink_metadata(dir).ok()?.modified().ok()?;
    quiet(modified, now).then_some(modified)
}

pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    FileStamp::from_metadata(&fs::symlink_metadata(path).ok()?)
}
