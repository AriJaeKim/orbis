//! Recovery for derived SQLite files only. Never infer permission to move a store
//! from an SQLite error alone.
#![forbid(unsafe_code)]

use crate::storage;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const KEEP: usize = 5;
const RECEIPT: &str = "metadata.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreClass {
    Rebuildable(RebuildableStore),
    Authoritative(AuthoritativeStore),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthoritativeStore {
    Backlog,
    Auth,
    Audit,
    Schedules,
    ProjectMemory,
    CollabBlackboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebuildableStore {
    RagIndex,
    SymbolGraph,
    RabitqVectors,
    AnalyticsCache,
}

impl RebuildableStore {
    // Positive list only. In particular docs.sqlite3 and analytics.sqlite3 are canonical.
    pub(crate) fn accepts(self, path: &Path) -> bool {
        if path.ancestors().skip(1).any(|parent| {
            parent
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("quarantine"))
        }) {
            return false;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        match self {
            Self::RagIndex => matches!(name, "symbols.sqlite3" | "rag.sqlite3"),
            Self::SymbolGraph => name == "symbol-graph.sqlite3",
            Self::RabitqVectors => name == "rabitq-vectors.sqlite3",
            Self::AnalyticsCache => name == "analytics-cache.sqlite3",
        }
    }
}

#[derive(Debug)]
pub enum QuarantineRefused {
    AuthoritativeStore,
    UnknownPath,
    NotCorrupt,
    Io(io::Error),
}

impl From<io::Error> for QuarantineRefused {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Force SQLite to read the header and parse the schema without running any
/// application SQL. A transient failure is never evidence of corruption.
pub(crate) fn corruption(path: &Path) -> Option<ErrorCode> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    db.busy_timeout(Duration::ZERO).ok()?;
    let error = db
        .pragma_update(None, "trusted_schema", false)
        .and_then(|()| db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(())))
        .err()?;
    error
        .sqlite_error_code()
        .filter(|code| matches!(code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase))
}

/// Publish one complete, private snapshot. Callers must close the failing
/// connection first. No filesystem access at all for authoritative stores.
pub fn quarantine_corrupt_store(
    path: &Path,
    class: StoreClass,
    reason: ErrorCode,
) -> Result<PathBuf, QuarantineRefused> {
    let StoreClass::Rebuildable(kind) = class else {
        return Err(QuarantineRefused::AuthoritativeStore);
    };
    if !kind.accepts(path) {
        return Err(QuarantineRefused::UnknownPath);
    }
    let label = match reason {
        ErrorCode::DatabaseCorrupt => "SQLITE_CORRUPT",
        ErrorCode::NotADatabase => "SQLITE_NOTADB",
        _ => return Err(QuarantineRefused::NotCorrupt),
    };
    storage::verify_local_path(path, true)?;
    let parent = path.parent().ok_or(QuarantineRefused::UnknownPath)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(QuarantineRefused::UnknownPath)?;
    if storage::regular_exists_no_follow(&parent.join(format!("{name}-journal")))? {
        return Err(QuarantineRefused::NotCorrupt);
    }
    let files = checked_files(parent, name)?;
    if corruption(path) != Some(reason) {
        return Err(QuarantineRefused::NotCorrupt);
    }
    // Recheck after serialization: a competing recovery may already have replaced it.
    let root = parent.join("quarantine");
    storage::private_dir(&root, true)?;
    let _lock = storage::lock(&root.join(".recovery.lock"))?
        .ok_or_else(|| io::Error::from(io::ErrorKind::WouldBlock))?;
    if corruption(path) != Some(reason) || checked_files(parent, name)? != files {
        return Err(QuarantineRefused::NotCorrupt);
    }
    let store = root.join(name);
    storage::private_dir(&store, true)?;
    publish_snapshot(&store, path, name, label, &files).map_err(Into::into)
}

fn checked_files(parent: &Path, name: &str) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for suffix in ["-wal", "-shm", ""] {
        let src = parent.join(format!("{name}{suffix}"));
        if suffix.is_empty() || storage::regular_exists_no_follow(&src)? {
            storage::open_local_mirror(&src)?;
            files.push(src);
        }
    }
    Ok(files)
}

fn publish_snapshot(
    store: &Path,
    path: &Path,
    name: &str,
    label: &str,
    files: &[PathBuf],
) -> io::Result<PathBuf> {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    let mut snapshots = snapshots(store, name)?;
    // A logical millisecond handles same-tick arrivals and backwards clock steps.
    let key = snapshots
        .last()
        .map_or(timestamp_ms, |(last, _)| timestamp_ms.max(last + 1));
    let snapshot = store.join(format!("{key:020}"));
    let stage = store.join(format!(".pending-{}", storage::nonce()?));
    storage::private_dir(&stage, false)?;
    let mut moved = Vec::new();
    let mut publish = || -> io::Result<()> {
        // Move the main file last, so a failed sidecar rename never exposes a
        // missing database with a stale WAL. Each rename stays on this volume.
        for src in files {
            let dst = stage.join(src.file_name().unwrap());
            fs::rename(src, &dst)?;
            moved.push((src, dst.clone()));
            let mut file = storage::open_local_mirror(&dst)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            #[cfg(windows)]
            storage::repair_private_acl(&dst)?;
            if src == path {
                let mut hasher = Sha256::new();
                io::copy(&mut file, &mut hasher)?;
                let receipt = serde_json::json!({
                    "reason": label, "timestamp_ms": timestamp_ms, "original_name": name,
                    "sha256": format!("{:x}", hasher.finalize()),
                });
                storage::atomic_private(&stage.join(RECEIPT), receipt.to_string().as_bytes())?;
            }
        }
        fs::rename(&stage, &snapshot)
    };
    if let Err(error) = publish() {
        // Do not overwrite a replacement or discard the staging copy if rollback fails.
        for (src, dst) in moved.into_iter().rev() {
            if matches!(storage::regular_exists_no_follow(src), Ok(false)) {
                let _ = fs::rename(dst, src);
            }
        }
        let _ = fs::remove_file(stage.join(RECEIPT));
        let _ = fs::remove_dir(stage);
        return Err(error);
    }
    snapshots.push((key, snapshot.clone()));
    for (_, old) in snapshots.iter().take(snapshots.len().saturating_sub(KEEP)) {
        // Never recursively remove unknown contents of a quarantine directory.
        for suffix in ["-wal", "-shm", ""] {
            storage::remove_if_present(&old.join(format!("{name}{suffix}")))?;
        }
        fs::remove_file(old.join(RECEIPT))?;
        fs::remove_dir(old)?;
    }
    Ok(snapshot)
}

fn snapshots(store: &Path, name: &str) -> io::Result<Vec<(u128, PathBuf)>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(store)? {
        let item = item?;
        let key = item.file_name();
        let Some(key) = key
            .to_str()
            .filter(|s| s.len() == 20 && s.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let path = item.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir()
            && !storage::is_reparse_or_symlink(&meta)
            && storage::regular_exists_no_follow(&path.join(RECEIPT))?
            && storage::regular_exists_no_follow(&path.join(name))?
        {
            entries.push((key.parse().map_err(io::Error::other)?, path));
        }
    }
    entries.sort_unstable();
    Ok(entries)
}

#[cfg(test)]
mod tests;
