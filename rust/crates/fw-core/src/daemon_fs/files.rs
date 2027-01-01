use super::*;
pub fn invalid(s: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.into())
}

pub fn nonce() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(hex::encode(bytes))
}

pub fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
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

pub fn to_absolute_no_collapse(dir: &Path) -> io::Result<PathBuf> {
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
pub fn verify_dir_no_reparse(dir: &Path) -> io::Result<()> {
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

pub fn ensure_dir_no_reparse(dir: &Path) -> io::Result<()> {
    verify_dir_no_reparse(dir)?;
    fs::create_dir_all(dir)?;
    verify_dir_no_reparse(dir)
}

pub fn verify_parent_no_reparse(path: &Path) -> io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => return Err(invalid("missing parent directory")),
    };
    verify_dir_no_reparse(parent)
}

pub fn verify_file_no_reparse(path: &Path) -> io::Result<()> {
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
pub fn regular_exists_no_follow(path: &Path) -> io::Result<bool> {
    Ok(regular_metadata_no_follow(path)?.is_some())
}

/// Use the same no-follow check for callers that also need the file stamp.
pub fn regular_metadata_no_follow(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) {
                return Err(invalid("redirected file"));
            }
            if !meta.is_file() {
                return Err(invalid("expected regular file"));
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn regular(path: &Path, options: &mut OpenOptions) -> io::Result<(File, fs::Metadata)> {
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
pub struct FileLock(pub(super) File);

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub fn lock(path: &Path) -> io::Result<Option<FileLock>> {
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
pub fn is_locked(path: &Path) -> io::Result<bool> {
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

pub fn read_with_permissions(path: &Path, limit: usize) -> io::Result<(Vec<u8>, Permissions)> {
    let (file, meta) = regular(path, OpenOptions::new().read(true))?;
    Ok((read_bounded(file, limit)?, meta.permissions()))
}

pub fn read_bounded(file: File, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    read_bounded_into(file, limit, &mut bytes)?;
    Ok(bytes)
}

pub fn read_bounded_into(file: File, limit: usize, bytes: &mut Vec<u8>) -> io::Result<()> {
    bytes.clear();
    file.take(limit as u64 + 1).read_to_end(bytes)?;
    if bytes.len() > limit {
        return Err(invalid("file exceeds size limit"));
    }
    Ok(())
}

pub fn read(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    Ok(read_with_permissions(path, limit)?.0)
}

pub fn remove_if_present(path: &Path) -> io::Result<()> {
    verify_parent_no_reparse(path)?;
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
