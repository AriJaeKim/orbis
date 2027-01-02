//! All leaf access is relative to a held directory. Lock guards release on drop.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path},
    time::Duration,
};

/// Sibling of the state directory so a replacement cannot discard an API pause.
/// Callers verify the directory and reject links before touching this path.
pub fn estop_latch_path(dir: &Path) -> io::Result<std::path::PathBuf> {
    let mut name = std::ffi::OsString::from(".");
    name.push(dir.file_name().ok_or_else(unsafe_path)?);
    name.push(".estop-latch");
    Ok(dir.with_file_name(name))
}

/// Check both pause markers under a resolved skill root. Unverified state means hold.
pub fn estop_active(root: &Path, daemon_dir: &str) -> bool {
    let Ok(skill_vdir) = VerifiedDir::strict(root) else {
        return true;
    };
    probe_estop(
        || sentinel_active(&skill_vdir, daemon_dir),
        || skill_vdir.estop_latch_present(&format!(".{daemon_dir}.estop-latch")),
    )
}

// A failed clear can install the latch and then unlink ESTOP between probes.
fn probe_estop(sentinel: impl FnOnce() -> bool, latch: impl FnOnce() -> io::Result<bool>) -> bool {
    sentinel() || !matches!(latch(), Ok(false))
}

#[test]
fn failed_clear_handoff_cannot_skip_both_estop_markers() {
    let latched = std::cell::Cell::new(false);
    assert!(probe_estop(
        || {
            // DELETE publishes the latch and removes ESTOP just before this read.
            latched.set(true);
            false
        },
        || Ok(latched.get()),
    ));
}

fn sentinel_active(skill_vdir: &VerifiedDir, daemon_dir: &str) -> bool {
    // Verify <skill>/daemon is a real directory (not a symlink or Windows reparse point)
    // before probing ESTOP relative to its open handle.
    let daemon_vdir = match skill_vdir.open_subdir(daemon_dir) {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    if !matches!(daemon_vdir.regular_exists("ESTOP"), Ok(false)) {
        return true;
    }
    skill_vdir.verify_subdir(daemon_dir, &daemon_vdir).is_err()
}

/// True only when the platform can positively establish process exit.
pub fn process_dead(pid: u32) -> bool {
    pid != 0 && platform::dead(pid)
}

mod locks;
pub use locks::{
    LOCK_STALE, LOCK_WAIT, ReadingsLock, START_TIME_TOLERANCE_S, SidecarLock, lock_readings,
    lock_sidecar, own_start_time_s, process_start_time_s, start_time_mismatch,
};
#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;
#[cfg(windows)]
pub use platform::{file_link_count, file_path_matches};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Directory,
    DirPin,
    Read,
    Probe,
    Append,
    Stage,
    Rotate,
    Sidecar,
    Legacy,
    Cleanup,
}
fn unsafe_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "unverified storage object or component",
    )
}
pub(crate) fn plain(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return false;
        }
    }
    meta.is_file() || meta.is_dir()
}

pub(crate) fn read_verified(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let path = absolute_path(path)?;
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(unsafe_path)?;
    VerifiedDir::strict(path.parent().ok_or_else(unsafe_path)?)?.bounded_read(name, limit)
}

fn component(name: &str) -> io::Result<()> {
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['\\', '/', ':', '\0']) {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    {
        let stem = name
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        let reserved = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
        if reserved
            || name.ends_with(['.', ' '])
            || name.contains(['<', '>', '"', '|', '?', '*'])
            || name.chars().any(|c| c < ' ')
        {
            return Err(unsafe_path());
        }
    }
    Ok(())
}
fn unique_token() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// A regular file's platform identity and byte length from the same verified handle.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FileFingerprint {
    pub id: (u64, u64),
    pub len_bytes: u64,
}

pub struct VerifiedDir {
    handle: File,
    chain_ids: Vec<(u64, u64)>,
    #[cfg(windows)]
    _ancestors: Vec<File>,
}
pub fn open_verified_dir(path: &Path) -> io::Result<VerifiedDir> {
    // Gate installations may have a junctioned ancestor. Resolve that prefix once,
    // then open every physical component (including the original leaf) no-follow.
    check_path(path)?;
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let physical_parent = parent.canonicalize()?;
        check_path(&physical_parent)?;
        return VerifiedDir::walk(&physical_parent.join(name));
    }
    VerifiedDir::walk(path)
}
/// Validate the raw spelling before Windows can normalize drive-relative or device names.
pub(crate) fn absolute_path(path: &Path) -> io::Result<std::path::PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(unsafe_path());
    }
    for part in path.components() {
        match part {
            Component::ParentDir => return Err(unsafe_path()),
            Component::Normal(s) => component(s.to_str().ok_or_else(unsafe_path)?)?,
            #[cfg(windows)]
            Component::Prefix(p) if !local_disk_prefix(p.kind()) || !path.is_absolute() => {
                return Err(unsafe_path());
            }
            _ => {}
        }
    }
    #[cfg(windows)]
    if path.has_root() && !path.is_absolute() {
        return Err(unsafe_path());
    }
    std::path::absolute(path)
}
#[cfg(windows)]
fn local_disk_prefix(prefix: std::path::Prefix<'_>) -> bool {
    matches!(
        prefix,
        std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
    )
}
fn check_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if local_disk_prefix(p.kind()))
    {
        return Err(unsafe_path());
    }
    Ok(())
}
impl VerifiedDir {
    /// Opens a directory without following symlinks or reparse points in any component.
    pub fn strict(path: &Path) -> io::Result<Self> {
        check_path(path)?;
        Self::walk(path)
    }
    fn walk(path: &Path) -> io::Result<Self> {
        let mut root = std::path::PathBuf::new();
        let mut parts = path.components().peekable();
        while parts
            .peek()
            .is_some_and(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        {
            root.push(parts.next().unwrap().as_os_str())
        }
        #[cfg(windows)]
        let mut ancestors = Vec::new();
        let mut handle = platform::root(&root)?;
        let mut chain_ids = vec![platform::id(&handle, true)?];
        for part in parts {
            let Component::Normal(s) = part else {
                return Err(unsafe_path());
            };
            let name = s.to_str().ok_or_else(unsafe_path)?;
            component(name)?;
            let next = platform::open(&handle, name, Mode::Directory)?;
            #[cfg(windows)]
            ancestors.push(handle);
            handle = next;
            chain_ids.push(platform::id(&handle, true)?);
        }
        Ok(Self {
            handle,
            chain_ids,
            #[cfg(windows)]
            _ancestors: ancestors,
        })
    }
    fn open_file(&self, name: &str, mode: Mode) -> io::Result<File> {
        component(name)?;
        let file = platform::open(&self.handle, name, mode)?;
        platform::id(&file, false)?;
        Ok(file)
    }
    fn leaf(&self, name: &str) -> io::Result<Option<File>> {
        match self.open_file(name, Mode::Probe) {
            Ok(f) => Ok(Some(f)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn verify(&self, name: &str, file: &File) -> io::Result<()> {
        if platform::id(&self.open_file(name, Mode::Probe)?, false)? != platform::id(file, false)? {
            return Err(unsafe_path());
        }
        Ok(())
    }
    pub fn bounded_read(&self, name: &str, limit: usize) -> io::Result<Vec<u8>> {
        let file = self.open_file(name, Mode::Read)?;
        let before = file.metadata()?;
        if before.len() > limit as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds byte limit",
            ));
        }
        let mut data = Vec::new();
        (&file)
            .take((limit as u64).saturating_add(1))
            .read_to_end(&mut data)?;
        if data.len() > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds byte limit",
            ));
        }
        self.verify(name, &file)
            .map_err(|_| io::Error::new(io::ErrorKind::Interrupted, "file changed during read"))?;
        let after = file.metadata()?;
        if before.len() != after.len()
            || before.modified()? != after.modified()?
            || after.len() != data.len() as u64
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "file changed during read",
            ));
        }
        Ok(data)
    }
    /// Read a file another process may still be publishing with [`Self::create_exclusive`].
    /// An empty, changing or still exclusively held file is read again for about a second.
    pub(crate) fn published_read(&self, name: &str, limit: usize) -> io::Result<Vec<u8>> {
        let mut attempts = 100_u32;
        loop {
            attempts -= 1;
            match self.bounded_read(name, limit) {
                Ok(data) if !data.is_empty() || attempts == 0 => return Ok(data),
                Ok(_) => {}
                Err(e)
                    if attempts > 0
                        && (e.kind() == io::ErrorKind::Interrupted || sharing(&e)) => {}
                Err(e) => return Err(e),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    /// Read at most the first `limit` bytes of a verified regular file. The file may
    /// still be growing: appended bytes do not change its head.
    pub fn bounded_head(&self, name: &str, limit: usize) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.open_file(name, Mode::Read)?
            .take(limit as u64)
            .read_to_end(&mut data)?;
        Ok(data)
    }
    /// Read at most the last `limit` bytes of a verified regular file.
    /// Returns the tail bytes and the file length observed before the read.
    pub fn bounded_tail(&self, name: &str, limit: usize) -> io::Result<(Vec<u8>, u64)> {
        let mut file = self.open_file(name, Mode::Read)?;
        let before = file.metadata()?;
        let start = before.len().saturating_sub(limit as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut data = Vec::new();
        (&file).take(limit as u64).read_to_end(&mut data)?;
        self.verify(name, &file)
            .map_err(|_| io::Error::new(io::ErrorKind::Interrupted, "file changed during read"))?;
        let after = file.metadata()?;
        if before.len() != after.len()
            || before.modified()? != after.modified()?
            || start + data.len() as u64 != after.len()
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "file changed during read",
            ));
        }
        Ok((data, before.len()))
    }
    pub fn dir_id(&self) -> io::Result<(u64, u64)> {
        platform::id(&self.handle, true)
    }
    /// Verified `(volume/dev, id/ino)` chain from filesystem root to this directory.
    pub fn chain_ids(&self) -> &[(u64, u64)] {
        &self.chain_ids
    }
    /// Move a child without replacing a concurrently created destination.
    #[cfg(unix)]
    pub(crate) fn rename_exclusive(&self, from: &str, to: &str) -> io::Result<()> {
        component(from)?;
        component(to)?;
        platform::restore_staged(&self.handle, from, to)
    }

    /// Open immediate subdirectory `name` relative to this directory handle without
    /// following symlinks or reparse points.
    pub fn open_subdir(&self, name: &str) -> io::Result<Self> {
        component(name)?;
        let handle = platform::open(&self.handle, name, Mode::Directory)?;
        let child_id = platform::id(&handle, true)?;
        let mut chain_ids = Vec::with_capacity(self.chain_ids.len() + 1);
        chain_ids.extend_from_slice(&self.chain_ids);
        chain_ids.push(child_id);
        #[cfg(windows)]
        let ancestors = {
            let mut list = Vec::with_capacity(self._ancestors.len() + 1);
            for ancestor in &self._ancestors {
                list.push(ancestor.try_clone()?);
            }
            list.push(self.handle.try_clone()?);
            list
        };
        Ok(Self {
            handle,
            chain_ids,
            #[cfg(windows)]
            _ancestors: ancestors,
        })
    }
    /// Open a delete-shareable pin handle for immediate subdirectory `name` relative
    /// to this directory without following redirects, and verify it matches `expected`.
    pub fn pin_subdir(&self, name: &str, expected: &Self) -> io::Result<File> {
        component(name)?;
        let pin = platform::open(&self.handle, name, Mode::DirPin)?;
        if platform::id(&pin, true)? != platform::id(&expected.handle, true)? {
            return Err(unsafe_path());
        }
        Ok(pin)
    }
    /// Confirm that `name` inside this directory still resolves without redirects
    /// to the exact directory object held by `expected`.
    pub fn verify_subdir(&self, name: &str, expected: &Self) -> io::Result<()> {
        component(name)?;
        let current = platform::open(&self.handle, name, Mode::Directory)?;
        if platform::id(&current, true)? != platform::id(&expected.handle, true)? {
            return Err(unsafe_path());
        }
        Ok(())
    }
    /// Create an empty private regular file `name` inside this directory only if absent.
    /// Never follows redirects or overwrites/truncates an existing regular file.
    pub fn create_empty_if_absent(&self, name: &str) -> io::Result<bool> {
        component(name)?;
        match platform::open(&self.handle, name, Mode::Stage) {
            Ok(file) => {
                platform::id(&file, false)?;
                file.sync_all()?;
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                self.leaf(name)?;
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
    /// Flush directory entries on Unix. No-op on platforms without directory fsync.
    pub fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.handle.sync_all()
        }
        #[cfg(not(unix))]
        {
            Ok(())
        }
    }
    /// Make a finished rename survive power loss. Some filesystems cannot sync a
    /// directory, and the new file is already in place, so that alone is not a failure.
    fn sync_replaced(&self) -> io::Result<()> {
        match self.sync() {
            Err(e) if !dir_sync_unsupported(&e) => Err(e),
            _ => Ok(()),
        }
    }
    pub fn estop_latch_present(&self, name: &str) -> io::Result<bool> {
        if self.regular_exists(name)? {
            return Ok(true);
        }
        #[cfg(unix)]
        {
            // Rollback may move the stage back between the two probes.
            Ok(self.regular_exists(&format!("{name}.removing"))? || self.regular_exists(name)?)
        }
        #[cfg(windows)]
        Ok(false)
    }

    /// Probe `name` relative to this directory without following redirects.
    /// Returns `Ok(false)` only when the entry is absent, `Ok(true)` for a regular
    /// single-link file, and `Err` for symlinks, reparse points, directories, or hard links.
    pub fn regular_exists(&self, name: &str) -> io::Result<bool> {
        Ok(self.leaf(name)?.is_some())
    }
    /// Snapshot a leaf without following redirects. Missing entries have no identity.
    pub fn file_fingerprint(&self, name: &str) -> io::Result<Option<FileFingerprint>> {
        let Some(file) = self.leaf(name)? else {
            return Ok(None);
        };
        Ok(Some(FileFingerprint {
            id: platform::id(&file, false)?,
            len_bytes: file.metadata()?.len(),
        }))
    }
    /// Remove a regular single-link file relative to this directory handle after
    /// verifying its content (when `max_bytes > 0`) and filesystem identity on the
    /// open handle. Returns `Ok(false)` when absent.
    pub fn remove_if_present_checked(
        &self,
        name: &str,
        max_bytes: usize,
        validate: impl FnOnce(&[u8]) -> io::Result<()>,
    ) -> io::Result<bool> {
        component(name)?;
        let file = match platform::open(&self.handle, name, Mode::Cleanup) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let file_id = platform::id(&file, false)?;
        let before = file.metadata()?;
        if max_bytes > 0 {
            let mut data = Vec::new();
            (&file)
                .take((max_bytes as u64).saturating_add(1))
                .read_to_end(&mut data)?;
            if data.len() > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "file exceeds byte limit",
                ));
            }
            validate(&data)?;
            let after = file.metadata()?;
            if before.len() != after.len()
                || before.modified()? != after.modified()?
                || after.len() != data.len() as u64
                || platform::id(&file, false)? != file_id
            {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "file changed during read",
                ));
            }
        }
        match platform::open(&self.handle, name, Mode::Probe) {
            Ok(probe) => {
                if platform::id(&probe, false)? != file_id {
                    return Err(unsafe_path());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if file.metadata()?.nlink() == 0 {
                        return Ok(false);
                    }
                }
                return Err(unsafe_path());
            }
            Err(e) => return Err(e),
        }
        #[cfg(windows)]
        {
            platform::remove(&self.handle, name, &file)?;
            Ok(true)
        }
        #[cfg(unix)]
        {
            self.remove_verified_unix(name, &file, file_id, max_bytes > 0, &before)
        }
    }
    #[cfg(unix)]
    fn remove_verified_unix(
        &self,
        name: &str,
        file: &File,
        file_id: (u64, u64),
        check_unchanged: bool,
        before: &std::fs::Metadata,
    ) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        // A final latch stays visible to other processes throughout verification
        // and unlink. Never overwrite a marker left by an interrupted clear.
        let latch = name.ends_with(".estop-latch");
        let stage = if latch {
            format!("{name}.removing")
        } else {
            format!(".{name}.{}.rm", unique_token()?)
        };
        let staged = if latch {
            platform::restore_staged(&self.handle, name, &stage)
        } else {
            platform::rename(&self.handle, name, file, &stage)
        };
        match staged {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if file.metadata()?.nlink() == 0 {
                    return Ok(false);
                }
                return Err(unsafe_path());
            }
            Err(e) => return Err(e),
        }
        let verified = (|| -> io::Result<()> {
            let staged = platform::open(&self.handle, &stage, Mode::Probe)?;
            if platform::id(&staged, false)? != file_id {
                return Err(unsafe_path());
            }
            if check_unchanged {
                let after = file.metadata()?;
                if before.len() != after.len() || before.modified()? != after.modified()? {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "file changed during read",
                    ));
                }
            }
            Ok(())
        })();
        if let Err(err) = verified {
            let _ = platform::restore_staged(&self.handle, &stage, name);
            return Err(err);
        }
        if let Err(err) = platform::remove(&self.handle, &stage, file)
            && (err.kind() != io::ErrorKind::NotFound || file.metadata()?.nlink() != 0)
        {
            let _ = platform::restore_staged(&self.handle, &stage, name);
            return Err(err);
        }
        if file.metadata()?.nlink() != 0 {
            return Err(unsafe_path());
        }
        Ok(true)
    }
    pub fn atomic_replace(&self, name: &str, data: &[u8]) -> io::Result<()> {
        self.atomic_replace_checked(name, data, || Ok(()))
    }

    /// Create `name` exclusively with `data`. Returns `Ok(true)` if created, `Ok(false)`
    /// if a file already exists at `name`. Never follows links or overwrites an existing file.
    pub fn create_exclusive(&self, name: &str, data: &[u8]) -> io::Result<bool> {
        let mut file = match self.open_file(name, Mode::Stage) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(err) => return Err(err),
        };
        file.write_all(data)?;
        file.sync_all()?;
        Ok(true)
    }

    /// Recheck the caller's precondition after syncing and before each rename.
    /// The caller must serialize writers through the entire operation.
    pub fn atomic_replace_checked<E: From<io::Error>>(
        &self,
        name: &str,
        data: &[u8],
        check: impl Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        self.leaf(name)?;
        let stage = format!(".{name}.{}.tmp", unique_token()?);
        let mut file = self.open_file(&stage, Mode::Stage)?;
        let result = (|| {
            file.write_all(data)?;
            file.sync_all()?;
            for attempt in 0..6 {
                self.leaf(name)?;
                self.verify(&stage, &file)?;
                check()?;
                // One syscall attempt per pass, so no retry skips the checks above.
                match platform::rename_once(&self.handle, &stage, &file, name) {
                    Err(e)
                        if attempt < 5
                            && (e.kind() == io::ErrorKind::PermissionDenied || sharing(&e)) =>
                    {
                        std::thread::sleep(platform::retry_delay(attempt))
                    }
                    Ok(()) => return self.sync_replaced().map_err(E::from),
                    Err(e) => return Err(E::from(e)),
                }
            }
            unreachable!()
        })();
        if result.is_err() && self.verify(&stage, &file).is_ok() {
            let _ = platform::remove(&self.handle, &stage, &file);
        }
        result
    }
    /// Rotate before appending when the previous file is strictly larger than limit.
    /// As in the Python gate, the caller serializes competing writers.
    pub fn rotating_append(
        &self,
        name: &str,
        keep: &str,
        limit: u64,
        data: &[u8],
    ) -> io::Result<()> {
        component(keep)?;
        if name == keep || cfg!(windows) && name.to_uppercase() == keep.to_uppercase() {
            return Err(unsafe_path());
        }
        for rotated in [false, true] {
            let mut file = self.open_file(name, Mode::Append)?;
            if rotated || file.metadata()?.len() <= limit {
                self.verify(name, &file)?;
                file.write_all(data)?;
                file.flush()?;
                file.sync_all()?;
                return Ok(());
            }
            let prior = platform::id(&file, false)?;
            // Windows append handles deny delete sharing. Recheck identity after reopening.
            drop(file);
            let current = self.open_file(name, Mode::Rotate)?;
            if prior != platform::id(&current, false)? {
                return Err(unsafe_path());
            }
            self.leaf(keep)?;
            self.verify(name, &current)?;
            platform::rename(&self.handle, name, &current, keep)?;
        }
        unreachable!()
    }
}
#[cfg(unix)]
fn dir_sync_unsupported(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
        || e.raw_os_error().is_some_and(|code| {
            [libc::EINVAL, libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS].contains(&code)
        })
}
#[cfg(not(unix))]
fn dir_sync_unsupported(_: &io::Error) -> bool {
    false
}
fn sharing(e: &io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))
}

#[cfg(test)]
mod durability_tests {
    use super::*;

    #[test]
    fn checked_replace_syncs_the_directory_and_keeps_the_old_file_on_refusal() {
        let root = std::env::temp_dir().join(format!("fw-replace-{}", unique_token().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let dir = VerifiedDir::strict(&root).unwrap();
        let ok = || Ok::<_, io::Error>(());
        dir.atomic_replace_checked("a.json", b"one", ok).unwrap();
        dir.atomic_replace_checked("a.json", b"two", ok).unwrap();
        dir.sync_replaced().unwrap();
        dir.atomic_replace_checked("a.json", b"three", || Err(io::Error::other("changed")))
            .unwrap_err();
        assert_eq!(std::fs::read(root.join("a.json")).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        drop(dir);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_unsupported_directory_syncs_are_ignored() {
        for code in [libc::EINVAL, libc::ENOTSUP, libc::ENOSYS, libc::EACCES] {
            assert!(dir_sync_unsupported(&io::Error::from_raw_os_error(code)));
        }
        for code in [libc::EIO, libc::ENOSPC] {
            assert!(!dir_sync_unsupported(&io::Error::from_raw_os_error(code)));
        }
    }
}
