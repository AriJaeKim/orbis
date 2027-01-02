#![allow(unsafe_code, reason = "audited FFI module: NT and Win32 file, lock and process calls")]
use super::*;
#[path = "windows_ntfs.rs"]
mod ntfs;
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    ptr::{null, null_mut},
};
use windows_sys::{
    Wdk::{Foundation::OBJECT_ATTRIBUTES, Storage::FileSystem as nt},
    Win32::{
        Foundation::*,
        Storage::FileSystem::*,
        System::{
            IO::IO_STATUS_BLOCK, Registry::*, SystemInformation::GetTickCount64, Threading::*,
        },
    },
};

fn check(status: NTSTATUS) -> io::Result<()> {
    if status == STATUS_DELETE_PENDING {
        // The default translation can collapse this transient state into access denied.
        Err(io::Error::from_raw_os_error(ERROR_DELETE_PENDING as i32))
    } else if status < 0 {
        // SAFETY: RtlNtStatusToDosError takes a status by value and has no pointer preconditions.
        Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ))
    } else {
        Ok(())
    }
}
const RW: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
pub(super) fn root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_TRAVERSE)
        .share_mode(RW)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}
pub(super) fn open(parent: &File, leaf: &str, mode: Mode) -> io::Result<File> {
    let mut wide: Vec<_> = leaf.encode_utf16().collect();
    let length = u16::try_from(wide.len() * 2).map_err(|_| unsafe_path())?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide.as_mut_ptr(),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as _,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let (access, share, disp) = match mode {
        Mode::Directory => (FILE_TRAVERSE, RW, nt::FILE_OPEN),
        Mode::DirPin => (FILE_READ_ATTRIBUTES, RW | FILE_SHARE_DELETE, nt::FILE_OPEN),
        Mode::Probe => (0, RW | FILE_SHARE_DELETE, nt::FILE_OPEN),
        Mode::Read => (FILE_READ_DATA, RW | FILE_SHARE_DELETE, nt::FILE_OPEN),
        Mode::Rotate => (DELETE, RW, nt::FILE_OPEN),
        Mode::Stage => (GENERIC_WRITE | DELETE, 0, nt::FILE_CREATE),
        Mode::Legacy => (GENERIC_WRITE | DELETE, RW, nt::FILE_CREATE),
        Mode::Append => (FILE_APPEND_DATA, RW, nt::FILE_OPEN_IF),
        Mode::Sidecar => (GENERIC_READ | GENERIC_WRITE, RW, nt::FILE_OPEN_IF),
        Mode::Cleanup => (FILE_READ_DATA | DELETE, FILE_SHARE_READ, nt::FILE_OPEN),
    };
    let mut handle = null_mut();
    let mut ios = IO_STATUS_BLOCK::default();
    let options = nt::FILE_SYNCHRONOUS_IO_NONALERT
        | nt::FILE_OPEN_REPARSE_POINT
        | if matches!(mode, Mode::Directory | Mode::DirPin) {
            nt::FILE_DIRECTORY_FILE
        } else {
            nt::FILE_NON_DIRECTORY_FILE
        };
    // SAFETY: parent keeps RootDirectory open. attrs, name and its UTF-16 buffer live until
    // this synchronous call returns; name holds their exact byte length. handle and ios are
    // writable, and the optional allocation-size and EA pointers are null.
    check(unsafe {
        nt::NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE | FILE_READ_ATTRIBUTES,
            &attrs,
            &mut ios,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disp,
            options,
            null(),
            0,
        )
    })?;
    // SAFETY: check succeeded, so NtCreateFile stored an open handle that nothing else
    // owns. File takes sole ownership and closes it once.
    Ok(unsafe { File::from_raw_handle(handle) })
}
fn file_information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the borrowed handle and i is writable for the entire call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut i) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(i)
}

/// Query the open file even if its original name has been replaced.
pub fn file_link_count(file: &File) -> io::Result<u32> {
    Ok(file_information(file)?.nNumberOfLinks)
}

pub(super) fn id(file: &File, dir: bool) -> io::Result<(u64, u64)> {
    let i = file_information(file)?;
    let index = (u64::from(i.nFileIndexHigh) << 32) | u64::from(i.nFileIndexLow);
    if index == 0
        || i.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (i.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != dir
        // SAFETY: file keeps the borrowed handle open for the call.
        || !dir && unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK
    {
        return Err(unsafe_path());
    }
    // A POSIX replace or delete can unlink the file between open and this query.
    if !dir && i.nNumberOfLinks == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "file unlinked after open",
        ));
    }
    if !dir && i.nNumberOfLinks != 1 {
        return Err(unsafe_path());
    }
    Ok((i.dwVolumeSerialNumber.into(), index))
}
pub(super) fn rename(parent: &File, _: &str, file: &File, dst: &str) -> io::Result<()> {
    ntfs::rename(parent, file, dst)
}
pub(super) fn rename_once(parent: &File, _: &str, file: &File, dst: &str) -> io::Result<()> {
    ntfs::rename_once(parent, file, dst)
}
pub(super) fn retry_delay(attempt: u32) -> Duration {
    ntfs::retry_delay(attempt)
}
pub(super) fn remove(_: &File, _: &str, file: &File) -> io::Result<()> {
    ntfs::remove(file)
}
pub(super) fn try_lock(file: &File) -> io::Result<()> {
    // SAFETY: file keeps the handle open. The zeroed OVERLAPPED selects offset 0. The
    // caller passes a synchronous handle from open(), so it is not used after return.
    if unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK,
            0,
            1,
            0,
            &mut Default::default(),
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
pub(super) fn unlock(file: &File) -> io::Result<()> {
    // SAFETY: file keeps the synchronous handle open, so the zeroed OVERLAPPED (offset 0)
    // is not used after return. The 1-byte range must match the one locked by try_lock().
    if unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut Default::default()) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
pub(super) fn host() -> Option<String> {
    let mut guid = [0u16; 128];
    let mut size = size_of_val(&guid) as u32;
    // SAFETY: both names are static NUL-terminated UTF-16. guid is writable for the byte
    // count held in size, and the unused type output is allowed to be null.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows_sys::core::w!("SOFTWARE\\Microsoft\\Cryptography"),
            windows_sys::core::w!("MachineGuid"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            guid.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if code != 0 {
        return None;
    }
    let guid = String::from_utf16(&guid[..guid.iter().position(|&c| c == 0)?]).ok()?;
    let guid = guid.trim().to_lowercase();
    if guid.is_empty() {
        return None;
    }
    let hash = format!("{:x}", Sha256::digest(format!("usage-lock:{guid}")));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    // SAFETY: GetTickCount64 has no arguments or preconditions.
    let uptime = unsafe { GetTickCount64() } as f64 / 1000.;
    if now < uptime {
        return None;
    }
    Some(format!(
        "Windows:{}:{}",
        &hash[..32],
        (now - uptime) as u64 / 10
    ))
}
fn final_path_len(file: &File, path: &mut [u16]) -> Option<usize> {
    let capacity = u32::try_from(path.len()).ok()?;
    // SAFETY: file owns the handle and capacity is the writable slice length in UTF-16 units.
    let n = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            capacity,
            VOLUME_NAME_DOS,
        )
    };
    (n != 0).then_some(n as usize)
}

/// Compare the handle's normalized DOS path exactly, without reopening the name.
pub fn file_path_matches(file: &File, expected: &Path) -> bool {
    let mut buffer = vec![0u16; expected.as_os_str().len() + 1];
    final_path_len(file, &mut buffer).is_some_and(|n| {
        n < buffer.len() && expected.as_os_str().encode_wide().eq(buffer[..n].iter().copied())
    })
}

pub(super) fn local(dir: &File, _: &Path) -> bool {
    const STACK_UNITS: usize = 512;
    const MAX_UNITS: usize = 32768;
    let mut path = [0u16; STACK_UNITS];
    let Some(n) = final_path_len(dir, &mut path) else {
        return false;
    };
    if n < path.len() {
        // A mount point may need a trailing backslash before the NUL.
        return local_volume(&path[..=n], &mut [0; STACK_UNITS + 1]);
    }
    // An insufficient buffer returns the required length including the NUL.
    if n > MAX_UNITS {
        return false;
    }
    let mut path = vec![0; n];
    let Some(len) = final_path_len(dir, &mut path).filter(|&len| len < n) else {
        return false;
    };
    local_volume(&path[..=len], &mut vec![0; MAX_UNITS])
}

fn local_volume(path: &[u16], volume: &mut [u16]) -> bool {
    // Require a DOS drive prefix (\\?\X:), excluding UNC volumes.
    const DOS_PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    if !path.starts_with(&DOS_PREFIX) || path.get(5) != Some(&u16::from(b':')) {
        return false;
    }
    // SAFETY: final_path_len succeeded with room for the terminator. The output
    // buffer covers the path including its NUL and is initialized to zero. volume.len()
    // bounds the write, and GetDriveTypeW only reads it after that call succeeds.
    unsafe {
        GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as _) != 0
            && GetDriveTypeW(volume.as_ptr()) == 3
    }
}
/// FILETIME ticks (100 ns) per second, and seconds from 1601-01-01 to the UNIX epoch.
const FILETIME_TICKS_PER_S: u64 = 10_000_000;
const FILETIME_UNIX_EPOCH_S: u64 = 11_644_473_600;
pub(super) fn start_time_s(pid: u32) -> Option<u64> {
    // SAFETY: OpenProcess takes only values; a null result is handled below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: process is a non-null handle owned here with query access. The four FILETIME
    // outputs are distinct and writable. It is closed exactly once and not used afterwards.
    let ok = unsafe {
        let ok = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        CloseHandle(process);
        ok
    };
    let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    (ok && ticks != 0)
        .then(|| (ticks / FILETIME_TICKS_PER_S).checked_sub(FILETIME_UNIX_EPOCH_S))
        .flatten()
        .filter(|&s| s > 0)
}
pub(super) fn dead(pid: u32) -> bool {
    // A signaled process handle is definitive even when the exit code is STILL_ACTIVE.
    // SAFETY: OpenProcess takes only values; a null result is checked before use.
    let waitable = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if !waitable.is_null() {
        // SAFETY: waitable is a non-null handle with SYNCHRONIZE access, still open.
        let status = unsafe { WaitForSingleObject(waitable, 0) };
        // SAFETY: this function owns waitable, closes it once and does not use it again.
        unsafe { CloseHandle(waitable) };
        if status != WAIT_FAILED {
            return status == WAIT_OBJECT_0;
        }
    }
    // Restricted processes may allow limited queries but deny synchronization.
    // SAFETY: OpenProcess takes only values; a null result is handled below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
    }
    let mut code = 0;
    // SAFETY: process is a non-null handle owned here with query access and code is
    // writable. The handle is closed exactly once and not used afterwards.
    unsafe {
        let ended = GetExitCodeProcess(process, &mut code) != 0 && code != 259;
        CloseHandle(process);
        ended
    }
}

#[test]
fn local_handles_paths_larger_than_stack_buffer() {
    let base = std::env::temp_dir().join(format!("fw-volume-{}", std::process::id()));
    std::fs::create_dir(&base).unwrap();
    let deep = base.join("a".repeat(180)).join("b".repeat(180)).join("c".repeat(180));
    std::fs::create_dir_all(&deep).unwrap();
    let opened = open_verified_dir(&deep).unwrap();
    assert_eq!(local(&opened.handle, &deep), local(&open_verified_dir(&base).unwrap().handle, &base));
    drop(opened);
    std::fs::remove_dir_all(base).unwrap();
}
