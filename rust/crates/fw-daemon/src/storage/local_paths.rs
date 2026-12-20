#![forbid(unsafe_code)]

use std::{fs, io, path::{Path, PathBuf}};

// Both daemons and hook repair write the same host provider files.
pub(crate) static PROVIDER_CONFIG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn provider_backup_root(home: &Path) -> PathBuf {
    home.join(".fleet-watch/backups/token-efficiency")
}

pub(crate) fn lock_provider_files(home: &Path) -> io::Result<super::FileLock> {
    verify_local_path(home, false)?;
    let dir = provider_backup_root(home);
    super::ensure_dir_no_reparse(&dir)?;
    super::lock(&dir.join("provider.lock"))?.ok_or_else(|| io::ErrorKind::WouldBlock.into())
}

#[cfg(windows)]
const DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const DRIVE_RAMDISK: u32 = 6;

pub(crate) fn verify_local_path(dir: &std::path::Path, allow_verbatim: bool) -> io::Result<()> {
    if !dir.is_absolute()
        || dir
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(super::invalid(
            "path must be an absolute path without parent traversal",
        ));
    }
    #[cfg(windows)]
    {
        let raw = dir.to_string_lossy();
        if !allow_verbatim
            && (raw.starts_with("\\\\")
                || raw.starts_with("//")
                || raw.starts_with("\\/")
                || raw.starts_with("/\\"))
        {
            return Err(super::invalid("path must be a local path"));
        }
        if !matches!(crate::volume::drive_type(dir), DRIVE_FIXED | DRIVE_RAMDISK) {
            return Err(super::invalid(
                "path must reside on a local fixed or RAM drive",
            ));
        }
    }
    #[cfg(not(windows))]
    let _ = allow_verbatim;
    Ok(())
}

pub(crate) fn reject_hard_links(file: &fs::File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.nlink() > 1 {
            return Err(super::invalid("hard-linked file rejected"));
        }
    }
    #[cfg(windows)]
    {
        if !fw_core::storage::file_link_count(file).is_ok_and(|links| links <= 1) {
            return Err(super::invalid("hard-linked file rejected"));
        }
    }
    Ok(())
}

/// Pin the file before reading. An ancestor swapped after canonicalization
/// must not redirect the read to another tree.
pub(crate) fn open_local_file(path: &Path) -> io::Result<fs::File> {
    #[cfg(unix)]
    let file = {
        let parent = path
            .parent()
            .ok_or_else(|| super::invalid("missing parent"))?;
        let name = path
            .file_name()
            .ok_or_else(|| super::invalid("missing file"))?;
        crate::unix_dir::open_regular(&crate::unix_dir::open_root(parent)?, name)?
    };
    #[cfg(windows)]
    let file = {
        let (file, _) = super::regular(path, fs::OpenOptions::new().read(true))?;
        if !fw_core::storage::file_path_matches(&file, path) {
            return Err(super::invalid("file redirected"));
        }
        file
    };
    #[cfg(not(any(unix, windows)))]
    let file = Err::<fs::File, _>(super::invalid("unsupported filesystem"))?;
    reject_hard_links(&file)?;
    Ok(file)
}

/// Hold the directory chain through publication. A path-only preflight cannot
/// prevent a junction swap while the private temporary file is being written.
#[cfg(windows)]
fn pin_directories(parent: &Path) -> io::Result<Vec<fs::File>> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let mut pins = Vec::new();
    let mut current = std::path::PathBuf::new();
    for component in parent.components() {
        current.push(component);
        if !matches!(component, std::path::Component::Normal(_)) {
            continue;
        }
        pins.push(pin_directory(&current, FILE_SHARE_READ | FILE_SHARE_WRITE)?);
    }
    Ok(pins)
}

#[cfg(windows)]
fn pin_directory(path: &Path, sharing: u32) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES,
    };
    // Attribute-only opens do not enforce share restrictions.
    let pin = fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .share_mode(sharing)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = pin.metadata()?;
    if !meta.is_dir() || super::is_reparse_or_symlink(&meta) {
        return Err(super::invalid("redirected directory"));
    }
    Ok(pin)
}

/// Resolve Windows path spelling only while the parent chain is pinned.
/// Unix opens each path component relative to the previous descriptor.
pub(crate) fn open_local_mirror(path: &Path) -> io::Result<fs::File> {
    #[cfg(windows)]
    {
        let parent = path.parent().ok_or_else(|| super::invalid("missing parent"))?;
        let name = path.file_name().ok_or_else(|| super::invalid("missing file"))?;
        let _pins = pin_directories(parent)?;
        open_local_file(&parent.canonicalize()?.join(name))
    }
    #[cfg(not(windows))]
    open_local_file(path)
}

/// Undo creation of a local mirror without following a replaced ancestor.
pub(crate) fn remove_local(path: &Path, expected: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| super::invalid("missing parent"))?;
    #[cfg(unix)]
    let name = path.file_name().ok_or_else(|| super::invalid("missing file"))?;
    #[cfg(windows)]
    let _pins = pin_directories(parent)?;
    #[cfg(unix)]
    let dir = crate::unix_dir::open_root(parent)?;
    let file = open_local_mirror(path)?;
    if super::read_bounded(file.try_clone()?, expected.len())? != expected {
        return Err(super::invalid("local file changed before rollback"));
    }
    #[cfg(unix)]
    return crate::unix_dir::unlink(&dir, name, &file);
    #[cfg(windows)]
    return fs::remove_file(path);
    #[cfg(not(any(unix, windows)))]
    Err(super::invalid("unsupported filesystem"))
}

pub(crate) fn atomic_private_local(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_private_local_checked(path, bytes, || Ok(()), &mut false)
}

/// Validate after staging and before every rename. Publication precedes directory sync.
pub(crate) fn atomic_private_local_checked(
    path: &Path,
    bytes: &[u8],
    validate: impl FnMut() -> io::Result<()>,
    published: &mut bool,
) -> io::Result<()> {
    *published = false;
    verify_local_path(path, false)?;
    let parent = path.parent().ok_or_else(|| super::invalid("missing parent"))?;
    #[cfg(windows)]
    {
        use std::io::Write;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let policy = super::private_file::OwnerOnly::new()?;
        // Deny directory mutation only until create_new makes the directory
        // nonempty. Keep the no-delete pins during the write and rename.
        let mut retries = super::LOCKED_RENAME_RETRIES;
        let (_pins, guard) = loop {
            let result = pin_directories(parent).and_then(|pins| {
                pin_directory(parent, FILE_SHARE_READ).map(|guard| (pins, guard))
            });
            match result {
                Ok(pair) => break pair,
                Err(e) if retries > 0 && e.raw_os_error() == Some(super::WIN_ERROR_SHARING_VIOLATION) => {
                    retries -= 1;
                    std::thread::sleep(std::time::Duration::from_millis(super::LOCKED_RENAME_RETRY_DELAY_MS));
                }
                Err(e) => return Err(e),
            }
        };
        if !fw_core::storage::file_path_matches(&guard, &parent.canonicalize()?) {
            return Err(super::invalid("redirected media parent"));
        }
        super::replace_with(path, policy.permissions(), Some(&policy), |file| {
            drop(guard);
            file.write_all(bytes)
        }, validate)?;
        *published = true;
        Ok(())
    }
    #[cfg(unix)]
    {
        let name = path.file_name().ok_or_else(|| super::invalid("missing file"))?;
        crate::unix_dir::atomic_private_checked(parent, name, bytes, validate, published)
    }
    #[cfg(not(any(unix, windows)))]
    Err(super::invalid("unsupported filesystem"))
}

#[cfg(all(test, windows))]
#[test]
fn media_pins_block_ancestor_and_destination_renames() {
    let root = super::tests::TempDir::new("media-pins");
    let state = root.path().join("state");
    let media = state.join("media");
    fs::create_dir_all(&media).unwrap();
    let pins = pin_directories(&media).unwrap();
    for dir in [&state, &media] {
        assert!(fs::rename(dir, dir.with_extension("moved")).is_err());
    }
    drop(pins);
    fs::rename(&media, media.with_extension("moved")).unwrap();
}

#[cfg(test)]
#[test]
fn concurrent_media_publications_keep_every_file() {
    let temp = super::tests::TempDir::new("media-publish");
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for id in 0..4 {
            let path = temp.path().join(format!("image-{id}.bin"));
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                let bytes = vec![id; 128 * 1024];
                atomic_private_local(&path, &bytes).unwrap();
                assert_eq!(fs::read(path).unwrap(), bytes);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    #[test]
    fn rejects_relative_and_parent_paths() {
        let dir = TempDir::new("local-paths");
        verify_local_path(dir.path(), false).unwrap();
        assert!(verify_local_path(Path::new("relative"), false).is_err());
        assert!(verify_local_path(&dir.path().join("../outside"), true).is_err());
    }

    #[test]
    fn rejects_hard_links_on_the_open_file() {
        let dir = TempDir::new("local-links");
        let path = dir.path().join("preview.png");
        fs::write(&path, b"preview").unwrap();
        let path = path.canonicalize().unwrap();
        let file = open_local_file(&path).unwrap();
        fs::hard_link(&path, dir.path().join("alias.png")).unwrap();
        assert!(reject_hard_links(&file).is_err());
        assert!(open_local_file(&path).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn only_accepts_verbatim_local_disks_when_permitted() {
        let dir = TempDir::new("local-drive");
        let canonical = dir.path().canonicalize().unwrap();
        assert!(verify_local_path(&canonical, false).is_err());
        verify_local_path(&canonical, true).unwrap();
        for raw in [r"\\server\share\a", r"\\?\UNC\server\share\a", r"\\.\C:\a"] {
            assert!(verify_local_path(Path::new(raw), true).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn rejects_junctions_and_checks_the_handle_after_replacement() {
        let dir = TempDir::new("local-redirect");
        let root = dir.path().canonicalize().unwrap();
        let target = root.join("target");
        fs::create_dir(&target).unwrap();
        let path = target.join("preview.png");
        fs::write(&path, b"preview").unwrap();
        let _guard = crate::storage::tests::RedirectGuard::new(
            dir.path().join("link"),
            &dir.path().join("target"),
        );
        assert!(open_local_file(&root.join("link").join("preview.png")).is_err());
        let file = open_local_file(&path).unwrap();
        let moved = target.join("moved.png");
        fs::rename(&path, &moved).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(!fw_core::storage::file_path_matches(&file, &path));
        assert!(fw_core::storage::file_path_matches(&file, &moved));
    }
}
