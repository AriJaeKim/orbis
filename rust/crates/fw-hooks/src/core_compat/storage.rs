//! OS-interoperable sidecar locks, atomic JSON replacement, bounded snapshot reader
//! (`mcp_sources.py` parity), and handle-relative verified directory storage (`gate_storage.py` parity).
#![allow(unsafe_code, reason = "audited FFI module: file locks and handle-relative storage on libc and Win32")]

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

mod atomic_io;
mod locks;
mod paths;
mod sources;
#[cfg(test)]
mod tests;
#[cfg(unix)]
mod unix_gate;
#[path = "verified_replace.rs"]
mod verified_replace;
#[cfg(windows)]
mod win_gate;

pub use atomic_io::{atomic_write_bytes, read_bytes_bounded, ReadState};
pub use locks::{lock_sidecar, LockError, SidecarLock};
pub use paths::{abspath, check_leaf_regular, expand_user, resolve_path};
pub(crate) use paths::{is_windows_device_path, path_eq_for_root, safe_under_root};
pub use sources::{read_json_object, snapshot_sources, SourceSnapshot};

use atomic_io::{stat_file, stat_path_nofollow, FileStamp};
use paths::{validate_component, validate_directory_path};
#[cfg(unix)]
use unix_gate::open_verified_dir_platform;

pub const MCP_MAX_BYTES: usize = 4 << 20;
pub const SOURCE_NAMES: [&str; 2] = ["claude_meter.json", "status.json"];

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
pub(super) fn open_lock_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(windows)]
pub(super) fn open_lock_file(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub(super) fn create_unique_temp(parent: &Path, base: &str) -> io::Result<(File, PathBuf)> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let name = format!("{base}.{pid}-{nanos:08x}-{seq}.tmp");
        let tmp_path = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(f) => return Ok((f, tmp_path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique temp file",
    ))
}

#[cfg(unix)]
pub(super) fn replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    use std::fs;
    fs::rename(src, dst)
}

#[cfg(windows)]
pub(super) fn replace_file(src: &Path, dst: &Path) -> io::Result<()> {
    // MoveFileExW(MOVEFILE_REPLACE_EXISTING) matches Python's `os.replace` on Windows.
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};
    let mut src_w: Vec<u16> = src.as_os_str().encode_wide().collect();
    src_w.push(0);
    let mut dst_w: Vec<u16> = dst.as_os_str().encode_wide().collect();
    dst_w.push(0);
    // SAFETY: `src_w` and `dst_w` are NUL-terminated UTF-16 buffers that outlive the call.
    let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(super) fn open_source_readonly(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)
    }
    #[cfg(windows)]
    {
        OpenOptions::new().read(true).open(path)
    }
}

/// Handle-pinned verified directory matching `gate_storage.py` + `gate_storage_windows.py`.
/// Refuses reparse points/symlinks on the directory itself and hardlinked/redirected leaves.
#[derive(Debug)]
pub struct VerifiedDir {
    #[cfg(unix)]
    fd: libc::c_int,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl Drop for VerifiedDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: `fd` was opened for this value, which is its only owner, and `drop` runs once.
        unsafe {
            libc::close(self.fd);
        }
        #[cfg(windows)]
        // SAFETY: `handle` was opened for this value, which is its only owner, and `drop` runs once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

/// Pin every component of the supplied directory without resolving links.
pub(crate) fn open_verified_dir_nofollow(path: &Path) -> io::Result<VerifiedDir> {
    validate_directory_path(path)?;
    open_verified_dir_platform(path)
}

pub fn open_verified_dir(path: &Path) -> io::Result<VerifiedDir> {
    validate_directory_path(path)?;
    // Resolve parent once (installed skill paths can have junctioned ancestors),
    // then open the daemon directory itself without following it.
    let target = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => resolve_path(parent)?.join(name),
        _ => path.to_path_buf(),
    };
    open_verified_dir_platform(&target)
}

#[cfg(unix)]
impl VerifiedDir {
    pub(super) fn posix_leaf_info(st: &libc::stat) -> io::Result<((u64, u64), u64)> {
        if st.st_ino == 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFREG || st.st_nlink != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unverified gate storage object",
            ));
        }
        #[allow(
            clippy::unnecessary_cast,
            reason = "the widths and signs of these `stat` fields differ between Unix targets"
        )]
        Ok(((st.st_dev as u64, st.st_ino as u64), st.st_size as u64))
    }

    pub(super) fn leaf(&self, name: &str) -> io::Result<Option<((u64, u64), u64)>> {
        use std::ffi::CString;
        validate_component(name)?;
        let c_name = CString::new(name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in component"))?;
        // SAFETY: `stat` holds only integers, so all-zero bytes are a valid value.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `self` keeps its descriptor open, `c_name` is a live NUL-terminated string,
        // and `st` is a writable `stat`.
        let rc =
            unsafe { libc::fstatat(self.fd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(err);
        }
        Ok(Some(Self::posix_leaf_info(&st)?))
    }
}

#[cfg(windows)]
fn open_verified_dir_platform(path: &Path) -> io::Result<VerifiedDir> {
    win_gate::open_dir(path)
}

#[cfg(windows)]
impl VerifiedDir {
    pub fn append_rotating(
        &self,
        name: &str,
        keep: &str,
        limit: usize,
        text: &str,
    ) -> io::Result<()> {
        win_gate::append_rotating(self.handle, name, keep, limit, text)
    }
}
