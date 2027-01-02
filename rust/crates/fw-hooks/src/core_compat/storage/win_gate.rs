//! Windows `NtCreateFile`/`NtSetInformationFile` handle-relative implementation of [`VerifiedDir`].

use super::*;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandle, WriteFile, BY_HANDLE_FILE_INFORMATION, DELETE,
    FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    OPEN_EXISTING, SYNCHRONIZE,
};

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const FILE_OPEN: u32 = 1;
const FILE_OPEN_IF: u32 = 3;
const FILE_DIRECTORY_FILE: u32 = 0x01;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_RENAME_INFORMATION: u32 = 10;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: HANDLE,
    object_name: *mut UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality_of_service: *mut c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: isize,
    information: usize,
}

#[repr(C)]
struct FileRenameInfo {
    replace_if_exists: u8,
    root_directory: HANDLE,
    file_name_length: u32,
    file_name: [u16; 1],
}

#[link(name = "ntdll")]
extern "system" {
    fn NtCreateFile(
        file_handle: *mut HANDLE,
        desired_access: u32,
        object_attributes: *mut ObjectAttributes,
        io_status_block: *mut IoStatusBlock,
        allocation_size: *const i64,
        file_attributes: u32,
        share_access: u32,
        create_disposition: u32,
        create_options: u32,
        ea_buffer: *mut c_void,
        ea_length: u32,
    ) -> NTSTATUS;

    fn NtSetInformationFile(
        file_handle: HANDLE,
        io_status_block: *mut IoStatusBlock,
        file_information: *const c_void,
        length: u32,
        file_information_class: u32,
    ) -> NTSTATUS;

    fn RtlNtStatusToDosError(status: NTSTATUS) -> u32;
}

fn nt_err(status: NTSTATUS) -> io::Error {
    // SAFETY: the call converts one integer status and touches no caller memory.
    let dos = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(dos as i32)
}

fn verified_info(handle: HANDLE, directory: bool) -> io::Result<((u32, u64), u64)> {
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` holds only integers, so all-zero bytes are valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a writable out-pointer. Every caller holds `handle` open for the
    // call, and the API only reads metadata through it.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
    let is_reparse = (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    if is_reparse || is_dir != directory || (!directory && info.nNumberOfLinks != 1) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "redirected_or_ambiguous_leaf",
        ));
    }
    let index = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    if index == 0 {
        return Err(io::Error::other("gate storage file ID unavailable"));
    }
    let size = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
    Ok(((info.dwVolumeSerialNumber, index), size))
}

pub(super) fn open_at(
    parent: HANDLE,
    name: &str,
    access: u32,
    share: u32,
    disposition: u32,
    directory: bool,
) -> io::Result<HANDLE> {
    validate_component(name)?;
    let mut utf16: Vec<u16> = name.encode_utf16().collect();
    let byte_len = utf16.len() * 2;
    if byte_len > 65532 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid gate storage component",
        ));
    }
    let mut ustr = UnicodeString {
        length: byte_len as u16,
        maximum_length: byte_len as u16,
        buffer: utf16.as_mut_ptr(),
    };
    let mut attrs = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: parent,
        object_name: &mut ustr,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut handle: HANDLE = std::ptr::null_mut();
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    let options = FILE_OPEN_REPARSE_POINT
        | FILE_SYNCHRONOUS_IO_NONALERT
        | if directory {
            FILE_DIRECTORY_FILE
        } else {
            FILE_NON_DIRECTORY_FILE
        };
    // SAFETY: `attrs`, `ustr` and the `utf16` buffer they point to all outlive the call,
    // `byte_len` is the exact size of that buffer, and `handle` and `iosb` are writable.
    // `FILE_SYNCHRONOUS_IO_NONALERT` means the kernel is done with `iosb` on return.
    // Callers keep `parent` open for the call.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &mut attrs,
            &mut iosb,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options,
            std::ptr::null_mut(),
            0,
        )
    };
    if status < 0 {
        return Err(nt_err(status));
    }
    Ok(handle)
}

pub fn open_dir(path: &Path) -> io::Result<VerifiedDir> {
    let mut comps = path.components().peekable();
    let mut anchor = PathBuf::new();
    while let Some(c) = comps.peek() {
        match c {
            Component::Prefix(_) | Component::RootDir => {
                anchor.push(c.as_os_str());
                comps.next();
            }
            _ => break,
        }
    }
    if anchor.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing anchor",
        ));
    }
    let mut wide: Vec<u16> = anchor.as_os_str().encode_wide().collect();
    wide.push(0);
    let access = FILE_READ_ATTRIBUTES | FILE_TRAVERSE;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call. The
    // security attributes and template handle may be null.
    let mut handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            share,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    if let Err(e) = verified_info(handle, true) {
        // SAFETY: `handle` is open, owned only by this function, and not used after the return.
        unsafe { CloseHandle(handle) };
        return Err(e);
    }
    for comp in comps {
        let Component::Normal(os_name) = comp else {
            continue;
        };
        let name = os_name.to_str().ok_or_else(|| {
            // SAFETY: `handle` is open, owned only by this function, and `?` returns right
            // after this closure, so it is not used again.
            unsafe { CloseHandle(handle) };
            io::Error::new(io::ErrorKind::InvalidInput, "non-utf8 path component")
        })?;
        let next = match open_at(handle, name, access, share, FILE_OPEN, true) {
            Ok(h) => h,
            Err(e) => {
                // SAFETY: `handle` is open, owned only by this function, and not used after the return.
                unsafe { CloseHandle(handle) };
                return Err(e);
            }
        };
        // SAFETY: `next` is open, so the parent is no longer needed. This function is its
        // only owner, and the next line replaces the closed value.
        unsafe { CloseHandle(handle) };
        handle = next;
        if let Err(e) = verified_info(handle, true) {
            // SAFETY: `handle` is open, owned only by this function, and not used after the return.
            unsafe { CloseHandle(handle) };
            return Err(e);
        }
    }
    Ok(VerifiedDir { handle })
}

pub fn leaf(dir: HANDLE, name: &str) -> io::Result<Option<((u32, u64), u64)>> {
    let h = match open_at(
        dir,
        name,
        FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        FILE_OPEN,
        false,
    ) {
        Ok(h) => h,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let res = verified_info(h, false);
    // SAFETY: `open_at` returned this handle to this function alone, and it is not used again.
    unsafe { CloseHandle(h) };
    res.map(Some)
}

fn verify_leaf(dir: HANDLE, name: &str, identity: (u32, u64)) -> io::Result<()> {
    match leaf(dir, name)? {
        Some((id, _)) if id == identity => Ok(()),
        _ => Err(io::Error::other("gate storage file changed")),
    }
}

#[cfg(test)]
pub(super) fn rename_name_offset() -> usize {
    std::mem::offset_of!(FileRenameInfo, file_name)
}

#[cfg(test)]
pub(super) fn rename_align() -> usize {
    std::mem::align_of::<FileRenameInfo>()
}

pub(super) fn build_rename_buffer(
    dir: HANDLE,
    destination: &str,
) -> io::Result<(Vec<u64>, usize)> {
    validate_component(destination)?;
    let utf16: Vec<u16> = destination.encode_utf16().collect();
    let name_bytes = utf16.len() * 2;
    if name_bytes > 65532 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid gate storage component",
        ));
    }
    let name_offset = std::mem::offset_of!(FileRenameInfo, file_name);
    let total = std::mem::size_of::<FileRenameInfo>().max(name_offset + name_bytes);
    const {
        assert!(std::mem::align_of::<u64>() >= std::mem::align_of::<FileRenameInfo>());
    }
    let words = total.div_ceil(std::mem::size_of::<u64>());
    let mut buf = vec![0u64; words];
    let info = buf.as_mut_ptr().cast::<FileRenameInfo>();
    // SAFETY: `buf` is zeroed, aligned for `FileRenameInfo` (asserted above) and at
    // least `total` bytes long, which covers both the structure and the name at
    // `name_offset`. Writing fields one by one keeps the zeroed padding initialized.
    // `utf16` holds `name_bytes` readable bytes in a separate allocation.
    unsafe {
        (*info).replace_if_exists = 1;
        (*info).root_directory = dir;
        (*info).file_name_length = name_bytes as u32;
        std::ptr::copy_nonoverlapping(
            utf16.as_ptr().cast::<u8>(),
            buf.as_mut_ptr().cast::<u8>().add(name_offset),
            name_bytes,
        );
    }
    Ok((buf, total))
}

pub(super) fn replace(dir: HANDLE, handle: HANDLE, destination: &str) -> io::Result<()> {
    let (buf, total) = build_rename_buffer(dir, destination)?;
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    // SAFETY: `buf` is 8-byte aligned, holds at least `total` bytes laid out as the
    // rename structure, and outlives the call. `iosb` is writable. `open_at` opens
    // handles for synchronous I/O, so the kernel is done with both on return.
    let status = unsafe {
        NtSetInformationFile(
            handle,
            &mut iosb,
            buf.as_ptr() as *const c_void,
            total as u32,
            FILE_RENAME_INFORMATION,
        )
    };
    if status < 0 {
        return Err(nt_err(status));
    }
    Ok(())
}

pub fn append_rotating(
    dir: HANDLE,
    name: &str,
    keep: &str,
    limit: usize,
    text: &str,
) -> io::Result<()> {
    validate_component(name)?;
    validate_component(keep)?;
    if name.eq_ignore_ascii_case(keep) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid gate log rotation settings",
        ));
    }
    if let Some((cur_id, cur_size)) = leaf(dir, name)? {
        if cur_size > limit as u64 {
            let rh = open_at(
                dir,
                name,
                FILE_READ_ATTRIBUTES | DELETE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_OPEN,
                false,
            )?;
            let rot_res = (|| -> io::Result<()> {
                let (id, _) = verified_info(rh, false)?;
                if id != cur_id {
                    return Err(io::Error::other("gate log changed before rotation"));
                }
                let _ = leaf(dir, keep)?;
                verify_leaf(dir, name, id)?;
                replace(dir, rh, keep)
            })();
            // SAFETY: `open_at` returned `rh` to this function alone, and it is not used again.
            unsafe { CloseHandle(rh) };
            rot_res?;
        }
    }
    let ah = open_at(
        dir,
        name,
        FILE_READ_ATTRIBUTES | FILE_APPEND_DATA,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        FILE_OPEN_IF,
        false,
    )?;
    let app_res = (|| -> io::Result<()> {
        let (id, _) = verified_info(ah, false)?;
        verify_leaf(dir, name, id)?;
        let bytes = text.as_bytes();
        let mut written: u32 = 0;
        // SAFETY: `ah` is open until after this closure, `bytes` is readable for the length
        // passed, and `written` is writable. A null OVERLAPPED is valid because `open_at`
        // opens the handle for synchronous I/O.
        let ok = unsafe {
            WriteFile(
                ah,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || written as usize != bytes.len() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    // SAFETY: `open_at` returned `ah` to this function alone, and it is not used again.
    unsafe { CloseHandle(ah) };
    app_res
}
