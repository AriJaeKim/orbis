//! A locked .pending file belongs to a single reservation. Only successful
//! collection creates a .tmp name, which belongs to the requester thereafter.
use super::{SecretBuf, nonce};
use crate::storage::{
    is_reparse_or_symlink, private_dir, reject_hard_links, verify_dir_no_reparse,
};
use same_file::Handle;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

#[cfg(windows)]
#[allow(unsafe_code, reason = "checks pipe and file ownership through Windows security calls")]
mod windows;

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

#[cfg(unix)]
#[allow(unsafe_code, reason = "reads the effective user ID through libc")]
fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

pub(super) fn directory(root: &Path) -> PathBuf {
    #[cfg(unix)]
    return root.join(format!("orbis-secrets-{}", uid()));
    #[cfg(not(unix))]
    root.join("orbis-secrets")
}

fn verify_private(file: &File, directory: bool) -> io::Result<()> {
    let meta = file.metadata()?;
    if is_reparse_or_symlink(&meta)
        || !(if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        })
    {
        return Err(denied());
    }
    if !directory {
        reject_hard_links(file)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = if directory { 0o700 } else { 0o600 };
        if meta.uid() != uid() || meta.mode() & 0o7777 != mode {
            return Err(denied());
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        windows::verify_owner_acl(file, directory)
    }
    #[cfg(not(any(unix, windows)))]
    Err(denied())
}

fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

fn verify_directory(dir: &Path) -> io::Result<()> {
    verify_dir_no_reparse(dir)?;
    verify_private(&options().open(dir)?, true)
}

pub(super) struct UnclaimedFile {
    path: PathBuf,
    handle: Handle,
}

impl UnclaimedFile {
    fn same_file(&self) -> bool {
        self.path
            .parent()
            .is_some_and(|dir| verify_dir_no_reparse(dir).is_ok())
            && fs::symlink_metadata(&self.path)
                .is_ok_and(|m| m.is_file() && !is_reparse_or_symlink(&m))
            && Handle::from_path(&self.path).is_ok_and(|h| h == self.handle)
    }

    fn validate(&self) -> io::Result<()> {
        verify_directory(self.path.parent().ok_or_else(denied)?)?;
        verify_private(self.handle.as_file(), false)?;
        if !self.same_file() {
            return Err(denied());
        }
        Ok(())
    }

    pub(super) fn claim(self) -> io::Result<Zeroizing<String>> {
        self.validate()?;
        let claimed = self
            .path
            .with_file_name(format!("fw-secret-{}.tmp", nonce()?));
        let text = Zeroizing::new(claimed.to_str().ok_or_else(denied)?.to_owned());
        // Unlike rename, hard_link cannot clobber an existing destination.
        fs::hard_link(&self.path, &claimed)?;
        Ok(text)
    }
}

impl Drop for UnclaimedFile {
    fn drop(&mut self) {
        if self.same_file() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) fn write_private_secret_file(
    root: &Path,
    secret: &SecretBuf,
) -> io::Result<UnclaimedFile> {
    let dir = directory(root);
    match private_dir(&dir, false) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        result => result?,
    }
    verify_directory(&dir)?;
    let path = dir.join(format!("fw-secret-{}.pending", nonce()?));
    let file = options().write(true).create_new(true).open(&path)?;
    let mut staged = UnclaimedFile {
        path,
        handle: Handle::from_file(file)?,
    };
    staged.handle.as_file().try_lock()?;
    #[cfg(windows)]
    crate::storage::repair_private_acl(&staged.path)?;
    staged.validate()?;
    staged.handle.as_file_mut().write_all(&secret.0)?;
    staged.handle.as_file().sync_all()?;
    Ok(staged)
}

const MAX_STARTUP_SWEEP_ENTRIES: usize = 256;

pub(super) fn sweep_startup(root: &Path) {
    let dir = directory(root);
    if verify_directory(&dir).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    sweep_entries(entries);
}

fn sweep_entries(entries: impl Iterator<Item = io::Result<fs::DirEntry>>) {
    // Errors and unrelated names also count against the startup budget.
    for entry in entries.take(MAX_STARTUP_SWEEP_ENTRIES).flatten() {
        let name = entry.file_name();
        let Some(hex) = name
            .to_str()
            .and_then(|s| s.strip_prefix("fw-secret-"))
            .and_then(|s| s.strip_suffix(".pending"))
        else {
            continue;
        };
        if hex.len() != 32 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            continue;
        }
        let path = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(file) = options().write(true).open(&path) else {
            continue;
        };
        if file.try_lock().is_err() || verify_private(&file, false).is_err() {
            continue;
        }
        if let Ok(handle) = Handle::from_file(file) {
            drop(UnclaimedFile { path, handle });
        }
    }
}

#[test]
fn startup_sweep_bounds_directory_reads_even_on_errors() {
    let mut entries = (0..MAX_STARTUP_SWEEP_ENTRIES + 1).map(|_| Err(denied()));
    sweep_entries(&mut entries);
    assert_eq!(entries.len(), 1);
}
