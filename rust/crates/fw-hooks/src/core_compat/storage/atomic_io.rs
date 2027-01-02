//! Atomic file replacement and bounded regular-file reader with identity/stability checks.

use super::paths::{check_leaf_regular, is_windows_device_path, safe_under_root};
use super::{create_unique_temp, open_source_readonly, replace_file};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

/// Write `data` to a per-call temp file `<name>.<unique>.tmp` in `path`'s parent directory
/// and atomically replace `path`, retrying on transient Windows sharing/permission conflicts.
/// Always cleans up the temp file on failure.
pub fn atomic_write_bytes(
    path: &Path,
    data: &[u8],
    check_leaf: bool,
    retries: usize,
    retry_base_ms: u64,
) -> io::Result<()> {
    if check_leaf {
        check_leaf_regular(path)?;
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing filename"))?;

    let (mut tmp_file, tmp_path) = create_unique_temp(parent, base)?;
    let write_res = (|| -> io::Result<()> {
        tmp_file.write_all(data)?;
        tmp_file.flush()?;
        drop(tmp_file);
        for i in 0..retries {
            match replace_file(&tmp_path, path) {
                Ok(()) => return Ok(()),
                Err(e) if is_retryable_replace_error(&e) && i + 1 < retries => {
                    thread::sleep(Duration::from_millis(retry_base_ms * (i as u64 + 1)));
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "replace retries exhausted",
        ))
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn is_retryable_replace_error(err: &io::Error) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
        err.kind() == io::ErrorKind::PermissionDenied
            || err.raw_os_error().is_some_and(|code| {
                code == ERROR_ACCESS_DENIED as i32 || code == ERROR_SHARING_VIOLATION as i32
            })
    }
    #[cfg(not(windows))]
    {
        err.kind() == io::ErrorKind::PermissionDenied
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadState {
    Ok,
    Missing,
    Unreadable,
    UnsafePath,
    ChangedDuringRead,
    TooLarge,
    Malformed,
}

impl ReadState {
    pub fn as_str(self) -> &'static str {
        match self {
            ReadState::Ok => "ok",
            ReadState::Missing => "missing",
            ReadState::Unreadable => "unreadable",
            ReadState::UnsafePath => "unsafe_path",
            ReadState::ChangedDuringRead => "changed_during_read",
            ReadState::TooLarge => "too_large",
            ReadState::Malformed => "malformed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    pub(super) dev: u64,
    pub(super) ino: u64,
    pub(super) size: u64,
    pub(super) mtime_ns: i128,
}

#[cfg(unix)]
pub(super) fn stat_path_nofollow(path: &Path) -> io::Result<(bool, FileStamp)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    let is_reg = meta.file_type().is_file();
    let mtime_ns = (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128);
    Ok((
        is_reg,
        FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_ns,
        },
    ))
}

#[cfg(unix)]
pub(super) fn stat_file(file: &File) -> io::Result<(bool, FileStamp)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    let is_reg = meta.file_type().is_file();
    let mtime_ns = (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128);
    Ok((
        is_reg,
        FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_ns,
        },
    ))
}

#[cfg(windows)]
fn stat_handle(handle: windows_sys::Win32::Foundation::HANDLE) -> io::Result<(bool, FileStamp)> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT,
    };
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` holds only integers, so all-zero bytes are valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a writable out-pointer. Both callers hold `handle` open for the
    // call, and the API only reads metadata through it.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let is_reg =
        info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0;
    let ino = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    let size = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
    let mtime_ticks = ((info.ftLastWriteTime.dwHighDateTime as u64) << 32)
        | (info.ftLastWriteTime.dwLowDateTime as u64);
    Ok((
        is_reg,
        FileStamp {
            dev: info.dwVolumeSerialNumber as u64,
            ino,
            size,
            mtime_ns: mtime_ticks as i128,
        },
    ))
}

#[cfg(windows)]
pub(super) fn stat_path_nofollow(path: &Path) -> io::Result<(bool, FileStamp)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call. The
    // security attributes and template handle may be null.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let res = stat_handle(handle);
    // SAFETY: `CreateFileW` returned this valid handle, this function is its only owner,
    // and nothing uses it afterwards.
    unsafe {
        CloseHandle(handle);
    }
    res
}

#[cfg(windows)]
pub(super) fn stat_file(file: &File) -> io::Result<(bool, FileStamp)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    stat_handle(file.as_raw_handle() as HANDLE)
}

fn same_file(a: FileStamp, b: FileStamp) -> bool {
    a.ino != 0 && b.ino != 0 && a.dev == b.dev && a.ino == b.ino
}

fn matches_path(path: &Path, opened: FileStamp) -> bool {
    stat_path_nofollow(path)
        .map(|(_, st)| same_file(st, opened))
        .unwrap_or(false)
}

/// Bounded regular-file read with identity/stability verification (`mcp_sources.read_bytes`).
pub fn read_bytes_bounded(
    path: &Path,
    root: Option<&Path>,
    max_bytes: usize,
) -> (Option<Vec<u8>>, ReadState) {
    if is_windows_device_path(path) {
        return (None, ReadState::UnsafePath);
    }
    for attempt in 0..4 {
        if let Some(r) = root {
            if !safe_under_root(path, r) {
                return (None, ReadState::UnsafePath);
            }
        }
        let (before_reg, before) = match stat_path_nofollow(path) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (None, ReadState::Missing),
            Err(e) if is_retryable_replace_error(&e) => {
                if attempt == 3 {
                    return (None, ReadState::Unreadable);
                }
                thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
                continue;
            }
            Err(_) => return (None, ReadState::Unreadable),
        };
        if !before_reg {
            return (None, ReadState::UnsafePath);
        }
        let file = match open_source_readonly(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (None, ReadState::Missing),
            Err(e) if is_retryable_replace_error(&e) => {
                if attempt == 3 {
                    return (None, ReadState::Unreadable);
                }
                thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
                continue;
            }
            Err(_) => return (None, ReadState::Unreadable),
        };
        let (init_reg, initial) = match stat_file(&file) {
            Ok(v) => v,
            Err(_) => return (None, ReadState::Unreadable),
        };
        if !init_reg {
            return (None, ReadState::UnsafePath);
        }
        if !same_file(before, initial) {
            return (None, ReadState::ChangedDuringRead);
        }
        if let Some(r) = root {
            if !safe_under_root(path, r) || !matches_path(path, initial) {
                return (None, ReadState::ChangedDuringRead);
            }
        }
        let mut raw = Vec::new();
        if let Err(e) = (&file).take((max_bytes + 1) as u64).read_to_end(&mut raw) {
            if is_retryable_replace_error(&e) && attempt < 3 {
                thread::sleep(Duration::from_millis(50 * (attempt as u64 + 1)));
                continue;
            }
            return (None, ReadState::Unreadable);
        }
        let (_, final_st) = match stat_file(&file) {
            Ok(v) => v,
            Err(_) => return (None, ReadState::Unreadable),
        };
        if root.is_some_and(|r| !safe_under_root(path, r))
            || !matches_path(path, initial)
            || !same_file(initial, final_st)
            || initial.size != final_st.size
            || initial.mtime_ns != final_st.mtime_ns
        {
            return (None, ReadState::ChangedDuringRead);
        }
        if raw.len() > max_bytes {
            return (None, ReadState::TooLarge);
        }
        return (Some(raw), ReadState::Ok);
    }
    (None, ReadState::Unreadable)
}
