/// Acquire before opening a write transaction. Never wait for a sidecar
/// while holding a SQLite write transaction, including during recovery.
pub(crate) fn store_lock(path: &Path) -> io::Result<fw_core::storage::SidecarLock> {
    fw_core::storage::lock_sidecar(path, fw_core::storage::LOCK_WAIT, crate::execution_journal::POLL)
}

use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};
#[cfg(windows)]
use std::thread;
#[cfg(any(windows, test))]
use std::time::{Duration, SystemTime};

/// Bounded retries when Windows open-file locks (AV/indexer/readers) block a rename.
/// Derived from `pingdotgg/t3code` (MIT, `packages/shared/src/atomicWrite.ts`): ~2 s cap.
#[cfg(windows)]
const LOCKED_RENAME_RETRIES: usize = 20;
/// Delay between bounded Windows rename retries.
#[cfg(windows)]
const LOCKED_RENAME_RETRY_DELAY_MS: u64 = 100;
#[cfg(windows)]
const WIN_ERROR_ACCESS_DENIED: i32 = 5;
#[cfg(windows)]
const WIN_ERROR_SHARING_VIOLATION: i32 = 32;
#[cfg(windows)]
const WIN_ERROR_LOCK_VIOLATION: i32 = 33;
#[cfg(unix)]
const DEFAULT_NEW_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const UNIX_PERM_MASK: u32 = 0o777;

mod file_stamp;
pub(crate) use file_stamp::{FileStamp, dir_stamp, file_stamp};
mod private_file;
pub(crate) use private_file::private_dir;
mod local_paths;
pub(crate) use local_paths::{
    PROVIDER_CONFIG_LOCK, atomic_private_local, atomic_private_local_checked, lock_provider_files,
    open_local_file, open_local_mirror, provider_backup_root, reject_hard_links, remove_local, verify_local_path,
};

pub(crate) fn invalid(s: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.into())
}

pub(crate) fn nonce() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(hex::encode(bytes))
}

pub(crate) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink()
            || (meta.file_attributes()
                & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                != 0)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

pub(crate) fn to_absolute_no_collapse(dir: &Path) -> io::Result<PathBuf> {
    if dir.is_absolute() {
        return Ok(dir.to_path_buf());
    }
    let has_root_or_prefix = dir
        .components()
        .next()
        .is_some_and(|c| matches!(c, Component::Prefix(_) | Component::RootDir));
    if has_root_or_prefix {
        std::path::absolute(dir)
    } else {
        Ok(std::env::current_dir()?.join(dir))
    }
}

/// Reject symlinks and Windows reparse points (including NTFS junctions) at `dir`
/// or any existing ancestor component, without calling `canonicalize()`.
pub(crate) fn verify_dir_no_reparse(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Err(invalid("empty directory path"));
    }
    let abs = to_absolute_no_collapse(dir)?;
    let mut cur = PathBuf::new();
    let mut missing = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                if missing {
                    return Err(invalid("parent traversal through nonexistent path"));
                }
                cur.push(comp.as_os_str());
            }
            Component::RootDir | Component::Normal(_) => {
                if missing {
                    continue;
                }
                cur.push(comp.as_os_str());
            }
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) {
                    return Err(invalid("redirected directory"));
                }
                if !meta.is_dir() {
                    return Err(invalid("expected directory"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing = true;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(crate) fn ensure_dir_no_reparse(dir: &Path) -> io::Result<()> {
    verify_dir_no_reparse(dir)?;
    fs::create_dir_all(dir)?;
    verify_dir_no_reparse(dir)
}

pub(crate) fn verify_parent_no_reparse(path: &Path) -> io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => return Err(invalid("missing parent directory")),
    };
    verify_dir_no_reparse(parent)
}

pub(crate) fn verify_file_no_reparse(path: &Path) -> io::Result<()> {
    verify_parent_no_reparse(path)?;
    let meta = fs::symlink_metadata(path)?;
    if is_reparse_or_symlink(&meta) {
        return Err(invalid("redirected file"));
    }
    if !meta.is_file() {
        return Err(invalid("expected regular file"));
    }
    Ok(())
}

/// Fail closed on symlinks (including dangling links), Windows reparse points, and
/// non-regular files instead of following targets like `Path::try_exists()`.
pub(crate) fn regular_exists_no_follow(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) {
                return Err(invalid("redirected file"));
            }
            if !meta.is_file() {
                return Err(invalid("expected regular file"));
            }
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)?
        .sync_all()
}

/// Directory fsync can fail on read-restricted dirs or filesystems without dir sync
/// even after the rename itself has already succeeded.
#[cfg(unix)]
pub(crate) fn is_ignorable_dir_sync_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    err.raw_os_error().is_some_and(|code| {
        code == libc::EINVAL
            || code == libc::ENOTSUP
            || code == libc::EOPNOTSUPP
            || code == libc::ENOSYS
    })
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetVersion {
    Missing,
    Existing {
        len: u64,
        modified: Option<SystemTime>,
        readonly: bool,
    },
}

#[cfg(any(windows, test))]
impl TargetVersion {
    fn is_readonly(&self) -> bool {
        matches!(self, Self::Existing { readonly: true, .. })
    }
}

#[cfg(windows)]
fn probe_target_version(path: &Path) -> Option<TargetVersion> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Some(TargetVersion::Existing {
            len: meta.len(),
            modified: meta.modified().ok(),
            readonly: meta.permissions().readonly(),
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(TargetVersion::Missing),
        Err(_) => None,
    }
}

#[cfg(windows)]
pub(crate) fn is_windows_rename_lock(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || matches!(
            err.raw_os_error(),
            Some(WIN_ERROR_ACCESS_DENIED | WIN_ERROR_SHARING_VIOLATION | WIN_ERROR_LOCK_VIOLATION)
        )
}

#[cfg(all(not(windows), test))]
fn is_windows_rename_lock(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
}

/// Retries a Windows rename while an open-file lock clears, stopping early if
/// the target is read-only or another writer replaces it concurrently.
///
/// Portions derived from `pingdotgg/t3code` (MIT License, Copyright (c) 2026 T3 Tools Inc.)
/// — `packages/shared/src/atomicWrite.ts`.
#[cfg(any(windows, test))]
fn rename_with_lock_retry<F, V, S>(
    max_retries: usize,
    retry_delay: Duration,
    mut probe_version: V,
    mut try_rename: F,
    mut sleep_fn: S,
) -> io::Result<()>
where
    F: FnMut() -> io::Result<()>,
    V: FnMut() -> Option<TargetVersion>,
    S: FnMut(Duration),
{
    let before = probe_version();
    let first_err = match try_rename() {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    let Some(before_ver) = before else {
        return Err(first_err);
    };
    if !is_windows_rename_lock(&first_err) || before_ver.is_readonly() {
        return Err(first_err);
    }
    for _ in 0..max_retries {
        sleep_fn(retry_delay);
        let current = probe_version();
        if current.as_ref() != Some(&before_ver) {
            break;
        }
        match try_rename() {
            Ok(()) => return Ok(()),
            Err(e) if !is_windows_rename_lock(&e) => return Err(e),
            Err(_) => {}
        }
    }
    Err(first_err)
}

pub(crate) fn regular(path: &Path, options: &mut OpenOptions) -> io::Result<(File, fs::Metadata)> {
    verify_parent_no_reparse(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let f = options.open(path)?;
    let meta = f.metadata()?;
    if is_reparse_or_symlink(&meta) {
        return Err(invalid("redirected file"));
    }
    if !meta.is_file() {
        return Err(invalid("expected regular file"));
    }
    Ok((f, meta))
}
/// Exclusive OS file lock guard that explicitly unlocks on drop so Unix
/// `flock(2)` releases immediately even when a sibling thread is mid-`fork()`.
#[must_use = "keep this lock guard alive for the duration of the critical section"]
#[derive(Debug)]
pub(crate) struct FileLock(File);

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn lock(path: &Path) -> io::Result<Option<FileLock>> {
    let (file, _) = regular(
        path,
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false),
    )?;
    match file.try_lock() {
        Ok(()) => Ok(Some(FileLock(file))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Probe whether an existing regular file currently holds an active OS lock
/// without creating it if absent. Fails closed on symlinks or reparse points.
pub(crate) fn is_locked(path: &Path) -> io::Result<bool> {
    let file = match regular(
        path,
        OpenOptions::new().read(true).write(true).truncate(false),
    ) {
        Ok((file, _)) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

pub(crate) fn read_with_permissions(
    path: &Path,
    limit: usize,
) -> io::Result<(Vec<u8>, Permissions)> {
    let (file, meta) = regular(path, OpenOptions::new().read(true))?;
    Ok((read_bounded(file, limit)?, meta.permissions()))
}

pub(crate) fn read_bounded(file: File, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read_bounded_into(file, limit, &mut bytes)?;
    Ok(bytes)
}

pub(crate) fn read_bounded_into(file: File, limit: usize, bytes: &mut Vec<u8>) -> io::Result<()> {
    bytes.clear();
    file.take(limit as u64 + 1).read_to_end(bytes)?;
    if bytes.len() > limit {
        return Err(invalid("file exceeds size limit"));
    }
    Ok(())
}

pub(crate) fn read(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    Ok(read_with_permissions(path, limit)?.0)
}

pub(crate) fn remove_if_present(path: &Path) -> io::Result<()> {
    verify_parent_no_reparse(path)?;
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

// Stage beside the destination so the replacement never crosses a volume.
pub(crate) fn atomic_with<T>(
    path: &Path,
    perms: Option<Permissions>,
    write_fn: impl FnOnce(&mut File) -> io::Result<T>,
) -> io::Result<T> {
    replace_with(path, perms, None, write_fn, || Ok(()))
}

/// Atomically writes a token or credential file that only its owner can open,
/// whatever the access of any earlier copy (see [`private_file`]).
pub(crate) fn atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let policy = private_file::OwnerOnly::new()?;
    replace_with(path, policy.permissions(), Some(&policy), |f| f.write_all(bytes), || Ok(()))
}

/// Re-applies the user-only DACL to an existing private regular file on Windows.
pub(crate) fn repair_private_acl(path: &Path) -> io::Result<()> {
    verify_file_no_reparse(path)?;
    private_file::OwnerOnly::new()?.repair_existing(path)
}

fn replace_with<T>(
    path: &Path,
    perms: Option<Permissions>,
    owner_only: Option<&private_file::OwnerOnly>,
    write_fn: impl FnOnce(&mut File) -> io::Result<T>,
    mut validate: impl FnMut() -> io::Result<()>,
) -> io::Result<T> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => return Err(invalid("missing parent directory")),
    };
    verify_dir_no_reparse(parent)?;
    let name = parent.join(format!(".fw-{}.tmp", nonce()?));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(DEFAULT_NEW_FILE_MODE);
    }
    let f = match owner_only {
        Some(policy) => policy.create_new(&mut options, &name)?,
        None => options.open(&name)?,
    };
    let temp = Temp(name);
    let out = {
        let mut f = f;
        let out = write_fn(&mut f)?;
        if let Some(mode) = perms {
            f.set_permissions(mode)?;
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = match fs::symlink_metadata(path) {
                    Ok(meta) if !is_reparse_or_symlink(&meta) => {
                        meta.permissions().mode() & UNIX_PERM_MASK
                    }
                    _ => DEFAULT_NEW_FILE_MODE,
                };
                f.set_permissions(Permissions::from_mode(mode))?;
            }
        }
        f.sync_all()?;
        out
    };
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let src: Vec<_> = temp.0.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        rename_with_lock_retry(
            LOCKED_RENAME_RETRIES,
            Duration::from_millis(LOCKED_RENAME_RETRY_DELAY_MS),
            || probe_target_version(path),
            || {
                validate()?;
                if unsafe {
                    MoveFileExW(
                        src.as_ptr(),
                        dst.as_ptr(),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                } == 0
                {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            },
            thread::sleep,
        )?;
    }
    #[cfg(unix)]
    {
        validate()?;
        fs::rename(&temp.0, path)?;
        if let Err(err) = sync_dir(parent)
            && !is_ignorable_dir_sync_error(&err)
        {
            return Err(err);
        }
    }
    Ok(out)
}

pub(crate) fn atomic(path: &Path, bytes: &[u8], perms: Option<Permissions>) -> io::Result<()> {
    atomic_with(path, perms, |f| f.write_all(bytes))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn temp_root(prefix: &str) -> PathBuf {
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let dir = base.join(format!("{prefix}-{}", nonce().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Scoped temp directory, removed on drop (including during a panic unwind).
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(prefix: &str) -> Self {
            Self(temp_root(prefix))
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn create_dir_redirect(link: &Path, target: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let status = std::process::Command::new("cmd")
                .creation_flags(0x08000000)
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!("mklink /J failed: {status}")));
            }
            Ok(())
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
    }

    pub(crate) fn remove_dir_redirect(link: &Path) {
        #[cfg(windows)]
        let _ = fs::remove_dir(link);
        #[cfg(unix)]
        let _ = fs::remove_file(link);
    }

    pub(crate) struct RedirectGuard(pub(crate) PathBuf);
    impl RedirectGuard {
        pub(crate) fn new(link: PathBuf, target: &Path) -> Self {
            create_dir_redirect(&link, target).unwrap();
            Self(link)
        }
    }
    impl Drop for RedirectGuard {
        fn drop(&mut self) {
            remove_dir_redirect(&self.0);
        }
    }

    pub(crate) struct RedirectFixture {
        pub(crate) root: PathBuf,
        pub(crate) target: PathBuf,
        pub(crate) link: PathBuf,
    }

    impl RedirectFixture {
        pub(crate) fn new(prefix: &str) -> Self {
            let root = temp_root(prefix);
            let target = root.join("target");
            let link = root.join("link");
            fs::create_dir(&target).unwrap();
            create_dir_redirect(&link, &target).unwrap();
            Self { root, target, link }
        }
    }

    impl Drop for RedirectFixture {
        fn drop(&mut self) {
            remove_dir_redirect(&self.link);
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn verify_dir_no_reparse_rejects_redirects_ancestors_and_files() {
        let f = RedirectFixture::new("fw-storage-reparse");
        let existing_sub = f.target.join("sub");
        fs::create_dir(&existing_sub).unwrap();
        let file = f.root.join("plain.txt");
        fs::write(&file, b"hi").unwrap();

        // Real directory, nonexistent child under real dir, and canonicalized path are accepted.
        verify_dir_no_reparse(&f.target).unwrap();
        verify_dir_no_reparse(&f.target.join("not-yet-created/nested")).unwrap();
        verify_dir_no_reparse(&fs::canonicalize(&f.target).unwrap()).unwrap();

        // Empty path, file, redirect itself, existing/missing children, and traversal through redirect are rejected.
        assert!(verify_dir_no_reparse(Path::new("")).is_err());
        assert!(verify_dir_no_reparse(&file).is_err());
        assert!(verify_dir_no_reparse(&f.link).is_err());
        assert!(verify_dir_no_reparse(&f.link.join("sub")).is_err());
        assert!(verify_dir_no_reparse(&f.link.join("missing/nested")).is_err());
        assert!(verify_dir_no_reparse(&f.link.join("..").join("target")).is_err());
    }

    #[test]
    fn atomic_rejects_redirected_parent_without_modifying_target() {
        let f = RedirectFixture::new("fw-storage-atomic");
        assert!(atomic(&f.link.join("status.json"), b"{}", None).is_err());
        assert!(atomic(&f.link.join("sub").join("status.json"), b"{}", None).is_err());
        assert!(fs::read_dir(&f.target).unwrap().next().is_none());
    }

    #[test]
    fn regular_exists_no_follow_fails_closed_on_redirects_dangling_links_and_dirs() {
        let root = temp_root("fw-storage-exists");
        let missing = root.join("missing.json");
        assert!(!regular_exists_no_follow(&missing).unwrap());

        let file = root.join("regular.json");
        fs::write(&file, b"{}").unwrap();
        assert!(regular_exists_no_follow(&file).unwrap());

        let subdir = root.join("dir.json");
        fs::create_dir(&subdir).unwrap();
        assert!(regular_exists_no_follow(&subdir).is_err());

        let target = root.join("target-dir");
        fs::create_dir(&target).unwrap();
        let redirect = RedirectGuard::new(root.join("redirect.json"), &target);
        // Live redirect fails closed.
        assert!(regular_exists_no_follow(&redirect.0).is_err());
        // Dangling redirect also fails closed instead of returning Ok(false).
        fs::remove_dir(&target).unwrap();
        assert!(regular_exists_no_follow(&redirect.0).is_err());
        drop(redirect);

        #[cfg(unix)]
        {
            let live_sym = root.join("live-sym.json");
            std::os::unix::fs::symlink(&file, &live_sym).unwrap();
            assert!(regular_exists_no_follow(&live_sym).is_err());
            let _ = fs::remove_file(&live_sym);

            let dangling_sym = root.join("dangling-sym.json");
            std::os::unix::fs::symlink(root.join("no-such-target"), &dangling_sym).unwrap();
            assert!(regular_exists_no_follow(&dangling_sym).is_err());
            let _ = fs::remove_file(&dangling_sym);
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_with_lock_retry_recovers_after_transient_lock() {
        let mut attempts = 0usize;
        let mut sleeps = 0usize;
        let res = rename_with_lock_retry(
            5,
            Duration::from_millis(1),
            || Some(TargetVersion::Missing),
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"))
                } else {
                    Ok(())
                }
            },
            |_| sleeps += 1,
        );
        assert!(res.is_ok());
        assert_eq!(attempts, 3);
        assert_eq!(sleeps, 2);
    }

    #[test]
    fn rename_with_lock_retry_does_not_retry_readonly_or_non_lock_errors() {
        let mut readonly_attempts = 0usize;
        let err = rename_with_lock_retry(
            5,
            Duration::from_millis(1),
            || {
                Some(TargetVersion::Existing {
                    len: 10,
                    modified: None,
                    readonly: true,
                })
            },
            || {
                readonly_attempts += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "readonly"))
            },
            |_| panic!("should not sleep for readonly target"),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(readonly_attempts, 1);

        let mut non_lock_attempts = 0usize;
        let err = rename_with_lock_retry(
            5,
            Duration::from_millis(1),
            || Some(TargetVersion::Missing),
            || {
                non_lock_attempts += 1;
                Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
            },
            |_| panic!("should not sleep for non-lock error"),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(non_lock_attempts, 1);
    }

    #[test]
    fn rename_with_lock_retry_aborts_when_target_changes_concurrently() {
        let mut probe_calls = 0usize;
        let mut rename_calls = 0usize;
        let err = rename_with_lock_retry(
            5,
            Duration::from_millis(1),
            || {
                probe_calls += 1;
                Some(TargetVersion::Existing {
                    len: if probe_calls == 1 { 10 } else { 20 },
                    modified: None,
                    readonly: false,
                })
            },
            || {
                rename_calls += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"))
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(rename_calls, 1);
        assert_eq!(probe_calls, 2);
    }

    #[test]
    fn file_lock_unlocks_on_drop_even_with_duplicated_handle() {
        let root = TempDir::new("fw-storage-flock");
        let path = root.path().join("test.lock");
        let guard = lock(&path).unwrap().expect("initial lock should succeed");
        // Duplicate the underlying handle to simulate a forked child briefly holding
        // the open file description before execve() closes O_CLOEXEC descriptors.
        let dup = guard.0.try_clone().unwrap();
        assert!(lock(&path).unwrap().is_none(), "second lock must see busy while held");
        drop(guard);
        let reacquired = lock(&path)
            .unwrap()
            .expect("explicit unlock on drop must release lock despite duplicated handle");
        drop(reacquired);
        drop(dup);
    }
}
