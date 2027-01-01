//! Native Windows volume classification and handle-bound directory operations.
use std::{
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::{Component, Path, Prefix},
};
use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL,
    ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, DELETE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, FileDispositionInfo, FileDispositionInfoEx,
    FileRenameInfo, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
    FindNextFileW, GetFileInformationByHandle, OPEN_EXISTING, SetFileInformationByHandle,
    WIN32_FIND_DATAW,
};

#[allow(unsafe_code, reason = "reads the drive type through Win32")]
pub(crate) fn drive_type(path: &Path) -> u32 {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return 0;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return 0;
    };
    if !path.is_absolute() {
        return 0;
    }
    let root = [letter as u16, 58, 92, 0];
    // SAFETY: root is a live, NUL-terminated UTF-16 drive root.
    unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) }
}

/// A DELETE-capable handle selects the source even if a pathname changes.
/// SetFileInformationByHandle takes a variable-length FILE_RENAME_INFO.
/// Use the Win32 layout with inline UTF-16 storage and no replacement flag.
#[allow(unsafe_code, reason = "renames by handle through Win32")]
pub(crate) fn rename_directory(file: &File, destination: &Path) -> io::Result<()> {
    #[repr(C)]
    struct Rename {
        flags: u32,
        root: *mut std::ffi::c_void,
        length: u32,
        name: [u16; 32768],
    }
    let mut info = Rename {
        flags: 0,
        root: std::ptr::null_mut(),
        length: 0,
        name: [0; 32768],
    };
    for (i, c) in destination.as_os_str().encode_wide().enumerate() {
        if c == 0 || i >= info.name.len() - 1 {
            return Err(io::Error::other("invalid quarantine path"));
        }
        info.name[i] = c;
        info.length += 2;
    }
    // SAFETY: file owns the handle throughout this synchronous call. Rename
    // has C layout matching FILE_RENAME_INFO, with length in bytes bounded
    // by the inline name buffer. The API only reads the supplied structure.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn is_disposition_ex_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error().map(|c| c as u32),
        Some(
            ERROR_INVALID_FUNCTION
                | ERROR_NOT_SUPPORTED
                | ERROR_INVALID_PARAMETER
                | ERROR_CALL_NOT_IMPLEMENTED
                | ERROR_INVALID_LEVEL
        )
    )
}

#[allow(unsafe_code, reason = "marks a handle for deletion through Win32")]
fn set_disposition_ex(file: &File, flags: u32) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO_EX { Flags: flags };
    // SAFETY: `file` owns the handle for the duration of this synchronous call, and `info`
    // is a live initialized FILE_DISPOSITION_INFO_EX matching the exact supplied byte size.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Mark an open handle for deletion using POSIX delete semantics (`FileDispositionInfoEx`)
/// so readonly files and files with open `FILE_SHARE_DELETE` handles unlink immediately
/// without leaving `STATUS_DELETE_PENDING` ghosts, with safe fallback on older filesystems.
#[allow(unsafe_code, reason = "marks a handle for deletion through Win32")]
pub(crate) fn mark_for_deletion(file: &File) -> io::Result<()> {
    let full_flags = FILE_DISPOSITION_FLAG_DELETE
        | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
    match set_disposition_ex(file, full_flags) {
        Ok(()) => return Ok(()),
        Err(err) if !is_disposition_ex_unsupported(&err) => return Err(err),
        Err(_) => {}
    }

    let posix_flags = FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS;
    match set_disposition_ex(file, posix_flags) {
        Ok(()) => return Ok(()),
        Err(err) if !is_disposition_ex_unsupported(&err) => return Err(err),
        Err(_) => {}
    }

    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: file owns the handle, and info is a live initialized disposition
    // structure of the exact size supplied for this synchronous call.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct FindHandle(HANDLE);
impl Drop for FindHandle {
    #[allow(unsafe_code, reason = "closes the owned find handle")]
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid search handle returned by `FindFirstFileExW`.
        unsafe {
            FindClose(self.0);
        }
    }
}

fn is_dot_or_dotdot(name: &[u16]) -> bool {
    name[0] == b'.' as u16 && (name[1] == 0 || (name[1] == b'.' as u16 && name[2] == 0))
}

fn is_ascii_dot_git(name: &[u16]) -> bool {
    name[0] == b'.' as u16
        && (name[1] == b'g' as u16 || name[1] == b'G' as u16)
        && (name[2] == b'i' as u16 || name[2] == b'I' as u16)
        && (name[3] == b't' as u16 || name[3] == b'T' as u16)
        && name[4] == 0
}

pub(crate) enum ReparseScanFailure {
    Forbidden(String),
    NestedGit,
    Io(io::Error),
}

/// Unlink a Windows reparse point (junction or symlink) without following its target.
/// Opens the link itself via `FILE_FLAG_OPEN_REPARSE_POINT`, verifies the open handle is a
/// reparse point, and marks only the link entry for POSIX deletion.
#[allow(unsafe_code, reason = "opens the link itself through CreateFileW")]
pub(crate) fn unlink_reparse_point(path: &Path) -> io::Result<()> {
    use std::os::windows::io::FromRawHandle;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated UTF-16 and lives across the synchronous CreateFileW call.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            DELETE | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh owned Win32 HANDLE returned by `CreateFileW`.
    let file = unsafe { File::from_raw_handle(raw) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` owns the live handle and `info` is valid writable storage.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Err(io::Error::other("reparse entry changed"));
    }
    mark_for_deletion(&file)
}

/// Single-pass Windows directory walk using `FindFirstFileExW(FindExInfoBasic, LARGE_FETCH)`
/// so `FILE_ATTRIBUTE_REPARSE_POINT` is inspected directly from kernel directory enumeration
/// with zero per-file `CreateFileW` / `GetFileAttributesExW` syscalls.
/// Returns `Ok(true)` if the entire tree was scanned, or `Ok(false)` if `sync_budget` was hit.
#[allow(unsafe_code, reason = "lists directories through FindFirstFileExW")]
pub(crate) fn verify_tree_no_reparse_win32(
    root: &Path,
    max_entries: usize,
    max_depth: usize,
    check_nested_git: bool,
    sync_budget: Option<usize>,
) -> Result<bool, ReparseScanFailure> {
    let mut stack: Vec<(Vec<u16>, usize)> = vec![(root.as_os_str().encode_wide().collect(), 0)];
    let mut seen = 0usize;
    let mut pattern: Vec<u16> = Vec::with_capacity(260);
    while let Some((dir_wide, depth)) = stack.pop() {
        pattern.clear();
        pattern.extend_from_slice(&dir_wide);
        if pattern.last() != Some(&(b'\\' as u16)) {
            pattern.push(b'\\' as u16);
        }
        let dir_prefix_len = pattern.len();
        pattern.push(b'*' as u16);
        pattern.push(0);

        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: `pattern` is NUL-terminated UTF-16 and `data` is writable initialized storage.
        let handle = unsafe {
            FindFirstFileExW(
                pattern.as_ptr(),
                FindExInfoBasic,
                std::ptr::from_mut(&mut data).cast(),
                FindExSearchNameMatch,
                std::ptr::null(),
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                continue;
            }
            return Err(ReparseScanFailure::Io(err));
        }
        let _guard = FindHandle(handle);
        loop {
            if !is_dot_or_dotdot(&data.cFileName) {
                seen += 1;
                if seen > max_entries {
                    return Err(ReparseScanFailure::Forbidden(format!(
                        "worktree exceeds maximum safe entry count ({max_entries})"
                    )));
                }
                if sync_budget.is_some_and(|limit| seen > limit) {
                    return Ok(false);
                }
                if data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(ReparseScanFailure::Forbidden(
                        "worktree contains a symlink or reparse point".into(),
                    ));
                }
                if check_nested_git && depth > 0 && is_ascii_dot_git(&data.cFileName) {
                    return Err(ReparseScanFailure::NestedGit);
                }
                if data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    if depth >= max_depth {
                        return Err(ReparseScanFailure::Forbidden(format!(
                            "worktree exceeds maximum safe directory depth ({max_depth})"
                        )));
                    }
                    let name_len = data
                        .cFileName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(data.cFileName.len());
                    let mut child = Vec::with_capacity(dir_prefix_len + name_len);
                    child.extend_from_slice(&pattern[..dir_prefix_len]);
                    child.extend_from_slice(&data.cFileName[..name_len]);
                    stack.push((child, depth + 1));
                }
            }
            // SAFETY: `handle` is live (owned by `_guard`) and `data` is valid writable storage.
            if unsafe { FindNextFileW(handle, &mut data) } == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    break;
                }
                return Err(ReparseScanFailure::Io(err));
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_SHARING_VIOLATION,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    #[test]
    fn disposition_ex_unsupported_error_classification() {
        for code in [
            ERROR_INVALID_FUNCTION,
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_PARAMETER,
            ERROR_CALL_NOT_IMPLEMENTED,
            ERROR_INVALID_LEVEL,
        ] {
            assert!(is_disposition_ex_unsupported(&io::Error::from_raw_os_error(
                code as i32
            )));
        }
        for code in [
            ERROR_ACCESS_DENIED,
            ERROR_SHARING_VIOLATION,
            ERROR_DIR_NOT_EMPTY,
        ] {
            assert!(!is_disposition_ex_unsupported(
                &io::Error::from_raw_os_error(code as i32)
            ));
        }
    }

    #[test]
    fn posix_disposition_deletes_readonly_file_with_open_share_delete_handle_without_ghosts() {
        let dir = crate::storage::tests::temp_root("fw-vol-posix-del");
        let file_path = dir.join("readonly.txt");
        fs::write(&file_path, b"readonly payload").unwrap();

        let mut perms = fs::metadata(&file_path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file_path, perms).unwrap();

        // Hold an active FILE_SHARE_DELETE reader open across deletion.
        let share_all = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let holder = fs::OpenOptions::new()
            .access_mode(FILE_READ_DATA)
            .share_mode(share_all)
            .open(&file_path)
            .unwrap();

        // Open delete-only handle without manually clearing the readonly attribute.
        let deleter = fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(share_all)
            .open(&file_path)
            .unwrap();
        mark_for_deletion(&deleter).unwrap();
        drop(deleter);

        // With POSIX delete semantics, the directory entry vanishes immediately even while
        // `holder` remains open — zero STATUS_DELETE_PENDING ghost.
        let err = fs::symlink_metadata(&file_path).unwrap_err();
        assert_eq!(
            err.kind(),
            io::ErrorKind::NotFound,
            "expected immediate NotFound without STATUS_DELETE_PENDING ghost, got: {err:?}"
        );

        // The parent directory is immediately empty and removable while `holder` is still open.
        fs::remove_dir(&dir).unwrap();
        assert!(!dir.exists());
        drop(holder);
    }
}
