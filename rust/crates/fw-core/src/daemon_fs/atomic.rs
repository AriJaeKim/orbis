use super::*;
/// Flush a directory entry. Windows may reject either the directory handle or
/// the flush, even when the caller can create files in the directory.
#[cfg(any(unix, windows))]
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.read(true).custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
        .open(dir)?
        .sync_all()
}

/// Directory fsync can fail on read-restricted dirs or filesystems without dir sync
/// even after the rename itself has already succeeded.
#[cfg(unix)]
pub fn is_ignorable_dir_sync_error(err: &io::Error) -> bool {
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
pub fn is_windows_rename_lock(err: &io::Error) -> bool {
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

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

// Stage beside the destination so the replacement never crosses a volume.
pub fn atomic_with<T>(
    path: &Path,
    perms: Option<Permissions>,
    write_fn: impl FnOnce(&mut File) -> io::Result<T>,
) -> io::Result<T> {
    replace_with(path, perms, None, write_fn, || Ok(()))
}

/// Atomically writes a token or credential file that only its owner can open,
/// whatever the access of any earlier copy (see [`private_file`]).
pub fn atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_private_with(path, |f| f.write_all(bytes))
}

/// Stream into a private file. Apply the owner-only policy before writing any bytes.
pub fn atomic_private_with<T>(
    path: &Path,
    write_fn: impl FnOnce(&mut File) -> io::Result<T>,
) -> io::Result<T> {
    let policy = private_file::OwnerOnly::new()?;
    replace_with(path, policy.permissions(), Some(&policy), write_fn, || Ok(()))
}

/// Re-applies the user-only DACL to an existing private regular file on Windows.
pub fn repair_private_acl(path: &Path) -> io::Result<()> {
    verify_file_no_reparse(path)?;
    private_file::OwnerOnly::new()?.repair_existing(path)
}

#[allow(unsafe_code, reason = "replaces the target through `MoveFileExW`")]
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
                // SAFETY: `src` and `dst` are NUL-terminated UTF-16 buffers that outlive the call.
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

pub fn atomic(path: &Path, bytes: &[u8], perms: Option<Permissions>) -> io::Result<()> {
    atomic_with(path, perms, |f| f.write_all(bytes))
}

#[cfg(windows)]
/// Keep every ancestor pinned until the rename, releasing the directory guard
/// only once the private temporary file is open.
pub fn publish_pinned(
    path: &Path,
    parent: &Path,
    bytes: &[u8],
    acquire: impl Fn() -> io::Result<(Vec<File>, File)>,
    validate: impl FnMut() -> io::Result<()>,
    published: &mut bool,
) -> io::Result<()> {
        use std::io::Write;
        let policy = super::private_file::OwnerOnly::new()?;
        // Deny directory mutation only until create_new makes the directory
        // nonempty. Keep the no-delete pins during the write and rename.
        let mut retries = super::LOCKED_RENAME_RETRIES;
        let (_pins, guard) = loop {
            let result = acquire();
            match result {
                Ok(pair) => break pair,
                Err(e) if retries > 0 && e.raw_os_error() == Some(super::WIN_ERROR_SHARING_VIOLATION) => {
                    retries -= 1;
                    std::thread::sleep(std::time::Duration::from_millis(super::LOCKED_RENAME_RETRY_DELAY_MS));
                }
                Err(e) => return Err(e),
            }
        };
        if !crate::storage::file_path_matches(&guard, &parent.canonicalize()?) {
            return Err(super::invalid("redirected media parent"));
        }
        replace_with(path, policy.permissions(), Some(&policy), |file| {
            drop(guard);
            file.write_all(bytes)
        }, validate)?;
        *published = true;
        Ok(())
    }

#[cfg(test)]
mod tests {
use super::*;
use crate::daemon_fs::tests::*;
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
