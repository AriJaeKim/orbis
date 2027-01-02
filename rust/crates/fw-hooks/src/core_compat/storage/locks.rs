//! OS-interoperable exclusive sidecar file locks (`flock` on Unix, `LockFileEx` byte 0 on Windows).

use super::open_lock_file;
use super::paths::check_leaf_regular;
use std::fs::File;
use std::io;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum LockError {
    Busy,
    Io(io::Error),
}

impl From<io::Error> for LockError {
    fn from(e: io::Error) -> Self {
        LockError::Io(e)
    }
}

/// Exclusive OS lock held on byte 0 of a persistent sidecar file.
/// Interoperable with Python `msvcrt.locking(fd, LK_NBLCK, 1)` on Windows
/// (`LockFileEx` byte 0) and `fcntl.flock(LOCK_EX | LOCK_NB)` on Unix.
/// The sidecar file is never removed.
pub struct SidecarLock {
    file: File,
}

impl Drop for SidecarLock {
    fn drop(&mut self) {
        let _ = unlock_file(&self.file);
    }
}

/// Acquire an exclusive non-blocking OS lock on byte 0 of `lock_path`, retrying every `poll`
/// until `wait` elapses. Refuses directories, symlinks, and Windows reparse points.
pub fn lock_sidecar(
    lock_path: &Path,
    wait: Duration,
    poll: Duration,
) -> Result<SidecarLock, LockError> {
    check_leaf_regular(lock_path)?;
    let file = open_lock_file(lock_path)?;
    verify_opened_lock_regular(&file)?;

    let deadline = Instant::now() + wait;
    loop {
        match try_lock_file(&file) {
            Ok(()) => return Ok(SidecarLock { file }),
            Err(LockError::Busy) => {
                if Instant::now() >= deadline {
                    return Err(LockError::Busy);
                }
                thread::sleep(poll);
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(unix)]
fn verify_opened_lock_regular(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular lock file",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_opened_lock_regular(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT,
    };
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` holds only integers, so all-zero bytes are valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file` keeps its handle open for the call and `info` is a writable out-pointer.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular lock file",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn try_lock_file(file: &File) -> Result<(), LockError> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `file` keeps its descriptor open for the call. `flock` takes no pointers.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => Err(LockError::Busy),
        _ => Err(LockError::Io(err)),
    }
}

#[cfg(unix)]
fn unlock_file(file: &File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `file` keeps its descriptor open for the call. `flock` takes no pointers.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn try_lock_file(file: &File) -> Result<(), LockError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    // SAFETY: all-zero bytes are a valid `OVERLAPPED`: integers and a null event handle,
    // which here means offset 0 and no completion event.
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: `file` keeps its handle open. The handle is synchronous and the lock fails
    // immediately, so the kernel does not use `ov` after the call returns.
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle() as HANDLE,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut ov,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
        Err(LockError::Busy)
    } else {
        Err(LockError::Io(err))
    }
}

#[cfg(windows)]
fn unlock_file(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
    use windows_sys::Win32::System::IO::OVERLAPPED;

    // SAFETY: all-zero bytes are a valid `OVERLAPPED`: integers and a null event handle,
    // which here means offset 0 and no completion event.
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: `file` keeps its handle open. The handle is synchronous, so the kernel
    // does not use `ov` after the call returns.
    let ok = unsafe { UnlockFileEx(file.as_raw_handle() as HANDLE, 0, 1, 0, &mut ov) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
