//! Create private, exclusive siblings and commit relative to a pinned parent.
//! Both backup and staging names are single components. Never follow a link.
use super::*;

impl VerifiedDir {
    #[cfg(unix)]
    fn create_private(&self, name: &str) -> io::Result<File> {
        use std::os::fd::FromRawFd;
        validate_component(name)?;
        let name = std::ffi::CString::new(name)?;
        // SAFETY: the directory lives through openat and the returned fd is owned.
        let fd = unsafe {
            libc::openat(
                self.fd,
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` just returned this non-negative descriptor and nothing else owns it,
        // so `File` becomes its only owner.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    #[cfg(windows)]
    fn create_private(&self, name: &str) -> io::Result<File> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        };
        const FILE_CREATE: u32 = 2;
        let handle = win_gate::open_at(
            self.handle,
            name,
            FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE,
            FILE_SHARE_READ,
            FILE_CREATE,
            false,
        )?;
        // SAFETY: open_at returns a newly owned handle on success.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    fn identity(&self, name: &str) -> io::Result<(u64, u64)> {
        #[cfg(unix)]
        let leaf = self.leaf(name)?;
        #[cfg(windows)]
        let leaf = win_gate::leaf(self.handle, name)?.map(|((dev, ino), size)| ((u64::from(dev), ino), size));
        leaf.map(|(id, _)| id)
            .ok_or_else(|| io::Error::other("missing regular file"))
    }

    pub(crate) fn save_new(&self, name: &str, bytes: &[u8]) -> io::Result<File> {
        let mut file = self.create_private(name)?;
        if let Err(error) = file
            .write_all(bytes)
            .and_then(|_| file.sync_all())
            .and_then(|_| self.verify_saved(name, &file))
        {
            self.discard(name, &file);
            return Err(error);
        }
        Ok(file)
    }

    fn verify_saved(&self, name: &str, file: &File) -> io::Result<()> {
        let (regular, stamp) = stat_file(file)?;
        if !regular || self.identity(name)? != (stamp.dev, stamp.ino) {
            return Err(io::Error::other("sibling changed"));
        }
        Ok(())
    }

    fn verified_identity(&self, path: &Path, name: &str) -> io::Result<FileStamp> {
        let (regular, stamp) = stat_path_nofollow(path)?;
        if !regular || self.identity(name)? != (stamp.dev, stamp.ino) {
            return Err(io::Error::other("configuration changed since inspection"));
        }
        Ok(stamp)
    }

    /// Check the pinned directory before copying private bytes into a sibling.
    pub(crate) fn backup_and_replace(
        &self,
        path: &Path,
        backup: &str,
        original: &[u8],
        bytes: &[u8],
        read: impl FnOnce() -> io::Result<Vec<u8>>,
    ) -> io::Result<()> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("invalid name"))?;
        self.verified_identity(path, name)?;
        let file = self.save_new(backup, original)?;
        if let Err(error) = self.replace_unchanged(path, original, bytes, read) {
            self.discard(backup, &file);
            return Err(error);
        }
        Ok(())
    }

    /// Check the original bytes after staging, immediately before the rename.
    pub(crate) fn replace_unchanged(
        &self,
        path: &Path,
        original: &[u8],
        bytes: &[u8],
        read: impl FnOnce() -> io::Result<Vec<u8>>,
    ) -> io::Result<()> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("invalid name"))?;
        let tmp = format!(
            "{name}.{}.{}.tmp",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let file = self.save_new(&tmp, bytes)?;
        let result = (|| {
            let (regular, before) = stat_path_nofollow(path)?;
            if !regular || read()? != original || self.verified_identity(path, name)? != before {
                return Err(io::Error::other("configuration changed since inspection"));
            }
            self.verify_saved(&tmp, &file)?;
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                win_gate::replace(self.handle, file.as_raw_handle(), name)
            }
            #[cfg(unix)]
            {
                let src = std::ffi::CString::new(tmp.as_str())?;
                let dst = std::ffi::CString::new(name)?;
                // SAFETY: both component strings and the directory fd are live.
                if unsafe { libc::renameat(self.fd, src.as_ptr(), self.fd, dst.as_ptr()) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }
        })();
        if result.is_err() {
            self.discard(&tmp, &file);
        }
        result
    }

    fn discard(&self, tmp: &str, file: &File) {
        if self.verify_saved(tmp, file).is_ok() {
            #[cfg(unix)]
            if let Ok(src) = std::ffi::CString::new(tmp) {
                // SAFETY: only the verified, exclusive staging entry in this directory.
                unsafe {
                    libc::unlinkat(self.fd, src.as_ptr(), 0);
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                use windows_sys::Win32::Storage::FileSystem::{
                    FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
                };
                let info = FILE_DISPOSITION_INFO { DeleteFile: true };
                // SAFETY: delete only our staging file by its live handle.
                unsafe {
                    SetFileInformationByHandle(
                        file.as_raw_handle(),
                        FileDispositionInfo,
                        std::ptr::from_ref(&info).cast(),
                        std::mem::size_of_val(&info) as u32,
                    );
                }
            }
        }
    }
}
