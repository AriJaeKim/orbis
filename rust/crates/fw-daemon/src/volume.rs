//! Native Windows volume classification and handle-bound directory operations.
use std::{
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::{Component, Path, Prefix},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_DISPOSITION_INFO, FileDispositionInfo, FileRenameInfo, SetFileInformationByHandle,
};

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

pub(crate) fn remove_empty_directory(file: &File) -> io::Result<()> {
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
