//! Recovery for derived SQLite files only. Never infer permission to move a store
//! from an SQLite error alone.
//! A symbol snapshot may contain manual repo registrations and unprocessed
//! purge queues. Persist .needs_full_reconcile before moving anything. Sync
//! rescans sources and checks managed vectors and documents before clearing
//! it. Unresolved manual labels require re-registration and leave it pending.
//! SQLite secure_delete does not erase snapshots, WALs or shared memory.
//! Retention unlinks private copies best-effort, without secure erasure.
#![deny(unsafe_code)]

use crate::storage;
use rusqlite::{ErrorCode, OpenFlags};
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
    OutsideOwnedRoot,
    NewerFormat,
    NotCorrupt,
    Io(io::Error),
}

impl From<io::Error> for QuarantineRefused {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(crate) const RECONCILE: &str = ".needs_full_reconcile";

/// On Windows, SQLite can overwrite a bad header's shared memory even on a
/// read-only open. Never use this raw handle on the POSIX reader path.
pub(crate) fn invalid_header(path: &Path) -> Result<bool, QuarantineRefused> {
    use std::io::Read;
    let mut file = storage::open_local_mirror(path)?;
    let mut header = [0; 100];
    let len = file.metadata()?.len().min(100) as usize;
    file.read_exact(&mut header[..len])?;
    if header.starts_with(b"SQLite format 3\0") {
        if header[19] > 2 {
            return Err(QuarantineRefused::NewerFormat);
        }
        return Ok(false);
    }
    #[cfg(windows)]
    file.try_lock().map_err(io::Error::from)?;
    Ok(len != 0)
}

pub(crate) fn corruption(path: &Path) -> Option<ErrorCode> {
    #[cfg(windows)]
    if invalid_header(path).ok()? {
        return Some(ErrorCode::NotADatabase);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let error = fw_core::coach_sqlite::open(path, flags)
        .and_then(|db| {
            db.busy_timeout(Duration::ZERO)?;
            db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
        })
        .err()?;
    error
        .sqlite_error_code()
        .filter(|code| matches!(code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase))
}

pub(crate) fn owned_parent<'a>(
    root: &Path,
    path: &'a Path,
    class: StoreClass,
) -> Result<&'a Path, QuarantineRefused> {
    let StoreClass::Rebuildable(kind) = class else {
        return Err(QuarantineRefused::AuthoritativeStore);
    };
    if !kind.accepts(path) {
        return Err(QuarantineRefused::UnknownPath);
    }
    let parent = path.parent().ok_or(QuarantineRefused::UnknownPath)?;
    for dir in [root, parent] {
        storage::verify_local_path(dir, true)?;
        storage::verify_dir_no_reparse(dir)?;
    }
    if !parent.canonicalize()?.starts_with(root.canonicalize()?) {
        return Err(QuarantineRefused::OutsideOwnedRoot);
    }
    Ok(parent)
}

/// The profile selects the root independently of the candidate file name.
/// Keep the same lock from diagnosis through publication of the replacement.
pub(crate) struct Recovery<'a> {
    _lock: storage::FileLock,
    pub(crate) store: PathBuf,
    path: &'a Path,
    files: Vec<Source>,
    label: Option<&'static str>,
}

impl<'a> Recovery<'a> {
    pub(crate) fn begin(
        root: &Path,
        path: &'a Path,
        class: StoreClass,
        reason: Option<ErrorCode>,
    ) -> Result<Self, QuarantineRefused> {
        let parent = owned_parent(root, path, class)?;
        let name = path.file_name().unwrap().to_str().unwrap();
        let label = match reason {
            Some(ErrorCode::DatabaseCorrupt) => Some("SQLITE_CORRUPT"),
            Some(ErrorCode::NotADatabase) => Some("SQLITE_NOTADB"),
            Some(_) => return Err(QuarantineRefused::NotCorrupt),
            None => None,
        };
        let quarantine = parent.join("quarantine");
        let store = quarantine.join(name);
        if label.is_none() && !has_snapshot(path)? {
            return Err(QuarantineRefused::NotCorrupt);
        }
        // Refuse unsafe links before creating any directories, then recheck
        // the same file identities once competing recoveries are excluded.
        let mut files = checked_files(parent, name)?;
        storage::private_dir(&quarantine, true)?;
        let lock = storage::lock(&quarantine.join(".recovery.lock"))?
            .ok_or_else(|| io::Error::from(io::ErrorKind::WouldBlock))?;
        if storage::regular_exists_no_follow(path)? != label.is_some() {
            return Err(QuarantineRefused::NotCorrupt);
        }
        if checked_files(parent, name)? != files {
            return Err(QuarantineRefused::NotCorrupt);
        }
        if label.is_some() {
            let detected = if invalid_header(path)? {
                Some(ErrorCode::NotADatabase)
            } else {
                corruption(path)
            };
            // SQLite may initialize or rewrite the WAL index even on a read-only
            // probe. Pin the database and WAL throughout, then freeze all three.
            let probed = checked_files(parent, name)?;
            let shm = parent.join(format!("{name}-shm"));
            if detected != reason
                || files
                    .iter()
                    .filter(|f| f.path != shm)
                    .ne(probed.iter().filter(|f| f.path != shm))
                || files
                    .iter()
                    .any(|f| f.path == shm && !probed.iter().any(|g| g.path == shm && g.id == f.id))
            {
                return Err(QuarantineRefused::NotCorrupt);
            }
            files = probed;
        } else if !files.is_empty() || !has_snapshot(path)? {
            return Err(QuarantineRefused::NotCorrupt);
        }
        storage::private_dir(&store, true)?;
        // No current replacement exists yet. A later sweep would race our own build.
        if let Err(err) = sweep_staging(&store, ".fresh-", "fresh.sqlite3") {
            eprintln!("event=quarantine_sweep_failed error={err}");
        }
        Ok(Self {
            _lock: lock,
            store,
            path,
            files,
            label,
        })
    }

    pub(crate) fn publish(&self) -> Result<Option<PathBuf>, QuarantineRefused> {
        let parent = self.path.parent().unwrap();
        let name = self.path.file_name().unwrap().to_str().unwrap();
        if checked_files(parent, name)? != self.files {
            return Err(QuarantineRefused::NotCorrupt);
        }
        if name == "symbols.sqlite3" {
            storage::atomic_private(&parent.join(RECONCILE), b"1\n")?;
        }
        let Some(label) = self.label else {
            return Ok(None);
        };
        Ok(Some(publish_snapshot(
            &self.store,
            self.path,
            name,
            label,
            &self.files,
        )?))
    }
}

pub(crate) fn has_snapshot(path: &Path) -> io::Result<bool> {
    if !path.ends_with("symbols.sqlite3") {
        return Ok(false);
    }
    let store = path.with_file_name("quarantine").join("symbols.sqlite3");
    storage::verify_dir_no_reparse(&store)?;
    if !store.is_dir() {
        return Ok(false);
    }
    if !snapshots(&store, "symbols.sqlite3")?.is_empty() {
        return Ok(true);
    }
    // A crash between the last file rename and the directory rename can
    // leave the only copy staged. Keep it for diagnosis and resume the build.
    if storage::regular_exists_no_follow(&path.with_file_name(RECONCILE))? {
        for item in fs::read_dir(store)? {
            let item = item?;
            if is_stage(&item, ".pending-")
                && item.file_type()?.is_dir()
                && storage::verify_dir_no_reparse(&item.path()).is_ok()
                && storage::regular_exists_no_follow(&item.path().join("symbols.sqlite3"))?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Callers must supply the independently selected derived-store root and
/// close the failing connection first. Authoritative classes never touch disk.
pub fn quarantine_corrupt_store(
    root: &Path,
    path: &Path,
    class: StoreClass,
    reason: ErrorCode,
) -> Result<PathBuf, QuarantineRefused> {
    Recovery::begin(root, path, class, Some(reason))?
        .publish()?
        .ok_or(QuarantineRefused::NotCorrupt)
}

#[derive(PartialEq)]
struct Source {
    path: PathBuf,
    #[cfg(not(unix))]
    id: crate::tokens::FileIdentity,
    #[cfg(unix)]
    id: (u64, u64),
    len: u64,
    modified: SystemTime,
}

impl Source {
    fn read(path: PathBuf) -> io::Result<Self> {
        #[cfg(unix)]
        let (meta, id) = {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_file() || meta.nlink() != 1 {
                return Err(storage::invalid("unsafe quarantine source"));
            }
            let id = (meta.dev(), meta.ino());
            (meta, id)
        };
        #[cfg(not(unix))]
        let (meta, id) = {
            let file = storage::open_local_mirror(&path)?;
            let meta = file.metadata()?;
            let id = crate::tokens::file_identity(&file, &meta)
                .ok_or_else(|| storage::invalid("missing file identity"))?;
            (meta, id)
        };
        Ok(Self {
            path,
            id,
            len: meta.len(),
            modified: meta.modified()?,
        })
    }
}

fn checked_files(parent: &Path, name: &str) -> io::Result<Vec<Source>> {
    if storage::regular_exists_no_follow(&parent.join(format!("{name}-journal")))? {
        return Err(storage::invalid("rollback journal present"));
    }
    let mut files = Vec::new();
    for suffix in ["-wal", "-shm", ""] {
        let src = parent.join(format!("{name}{suffix}"));
        if storage::regular_exists_no_follow(&src)? {
            files.push(Source::read(src)?);
        }
    }
    Ok(files)
}

fn publish_snapshot(
    store: &Path,
    path: &Path,
    name: &str,
    label: &str,
    files: &[Source],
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
        for (i, source) in files.iter().enumerate() {
            if checked_files(path.parent().unwrap(), name)? != files[i..] {
                return Err(storage::invalid("store changed during quarantine"));
            }
            let src = &source.path;
            let dst = stage.join(src.file_name().unwrap());
            move_exclusive(src, &dst)?;
            moved.push((src, dst.clone()));
            let mut actual = Source::read(dst.clone())?;
            actual.path = src.clone();
            if &actual != source {
                return Err(storage::invalid("moved file identity changed"));
            }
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
        if !checked_files(path.parent().unwrap(), name)?.is_empty() {
            return Err(storage::invalid("live files reappeared"));
        }
        move_exclusive(&stage, &snapshot)
    };
    if let Err(error) = publish() {
        // Do not overwrite a replacement or discard the staging copy if rollback fails.
        for (src, dst) in moved.into_iter().rev() {
            let _ = move_exclusive(&dst, src);
        }
        let _ = fs::remove_file(stage.join(RECEIPT));
        let _ = fs::remove_dir(stage);
        return Err(error);
    }
    snapshots.push((key, snapshot.clone()));
    for (_, old) in snapshots.iter().take(snapshots.len().saturating_sub(KEEP)) {
        if let Err(err) = remove_snapshot(old, name) {
            eprintln!("event=quarantine_eviction_failed error={err}");
        }
    }
    if let Err(err) = sweep_staging(store, ".pending-", name) {
        eprintln!("event=quarantine_sweep_failed error={err}");
    }
    Ok(snapshot)
}

// Never follow redirects or recursively delete unrecognised contents.
fn remove_snapshot(dir: &Path, name: &str) -> io::Result<()> {
    storage::verify_dir_no_reparse(dir)?;
    for suffix in ["-wal", "-shm", ""] {
        storage::remove_if_present(&dir.join(format!("{name}{suffix}")))?;
    }
    storage::remove_if_present(&dir.join(RECEIPT))?;
    fs::remove_dir(dir)
}

fn is_stage(item: &fs::DirEntry, prefix: &str) -> bool {
    item.file_name()
        .to_str()
        .and_then(|k| k.strip_prefix(prefix))
        .is_some_and(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn sweep_staging(store: &Path, prefix: &str, name: &str) -> io::Result<()> {
    // The per-store recovery lock excludes any live publisher.
    for item in fs::read_dir(store)? {
        let item = item?;
        if is_stage(&item, prefix)
            && let Err(err) = remove_stage(&item.path(), prefix, name)
        {
            eprintln!("event=quarantine_staging_cleanup_failed error={err}");
        }
    }
    Ok(())
}

fn remove_stage(dir: &Path, prefix: &str, name: &str) -> io::Result<()> {
    storage::verify_dir_no_reparse(dir)?;
    if prefix == ".fresh-" {
        storage::remove_if_present(&dir.join("fresh.sqlite3-journal"))?;
    } else if !storage::regular_exists_no_follow(&dir.join(name))?
        && storage::regular_exists_no_follow(&dir.join(format!("{name}-wal")))?
    {
        // A crash before the main rename can strand the only WAL here.
        // A later successful publication does not make those frames redundant.
        return Ok(());
    }
    remove_snapshot(dir, name)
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

// Each move must fail if a competing recovery has already published the
// destination. In particular rollback must never replace a live database.
#[cfg(windows)]
#[allow(unsafe_code, reason = "calls MoveFileExW, which refuses to replace the target")]
pub(crate) fn move_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use fw_core::storage::VerifiedDir;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    fn pin(path: &Path) -> io::Result<(VerifiedDir, Vec<u16>)> {
        let parent = path
            .parent()
            .ok_or_else(|| storage::invalid("missing parent"))?;
        let guard = VerifiedDir::strict(parent)?;
        let path = parent.canonicalize()?.join(
            path.file_name()
                .ok_or_else(|| storage::invalid("missing name"))?,
        );
        let wide = path.as_os_str().encode_wide().chain(Some(0)).collect();
        Ok((guard, wide))
    }
    let (_source, from) = pin(from)?;
    let (_target, to) = pin(to)?;
    // SAFETY: Both buffers are NUL-terminated and live through this call.
    // Zero flags disallow replacement and cross-volume copy fallback.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
pub(crate) fn move_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{RenameFlags, renameat_with};
    let source = crate::unix_dir::open_root(from.parent().unwrap())?;
    let target = crate::unix_dir::open_root(to.parent().unwrap())?;
    renameat_with(
        &source,
        from.file_name().unwrap(),
        &target,
        to.file_name().unwrap(),
        RenameFlags::NOREPLACE,
    )?;
    Ok(())
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple"
)))]
pub(crate) fn move_exclusive(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("exclusive rename unsupported"))
}

#[cfg(test)]
mod tests;
