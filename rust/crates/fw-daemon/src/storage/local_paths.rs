use std::{fs, io, path::Path};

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
        let letter = match dir.components().next() {
            Some(std::path::Component::Prefix(p)) => match p.kind() {
                std::path::Prefix::Disk(d) => d,
                std::path::Prefix::VerbatimDisk(d) if allow_verbatim => d,
                _ => return Err(super::invalid("path must use a local disk")),
            },
            _ => return Err(super::invalid("path must use a local disk")),
        };
        let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
        // SAFETY: root is a NUL-terminated UTF-16 drive root valid for this call.
        let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) };
        if !matches!(kind, DRIVE_FIXED | DRIVE_RAMDISK) {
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
        use std::os::windows::io::AsRawHandle;
        let mut info: windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION =
            unsafe { std::mem::zeroed() };
        // SAFETY: file handle is valid for the duration of this call and info is writable.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle(
                file.as_raw_handle(),
                &mut info,
            )
        };
        if ok == 0 || info.nNumberOfLinks > 1 {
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
        use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
        let (file, _) = super::regular(path, fs::OpenOptions::new().read(true))?;
        let mut buffer = vec![0u16; path.as_os_str().len() + 1];
        // SAFETY: the open handle and writable buffer remain valid for the call.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        if len == 0
            || len >= buffer.len()
            || std::ffi::OsString::from_wide(&buffer[..len]) != path.as_os_str()
        {
            return Err(super::invalid("file redirected"));
        }
        file
    };
    #[cfg(not(any(unix, windows)))]
    let file = Err::<fs::File, _>(super::invalid("unsupported filesystem"))?;
    reject_hard_links(&file)?;
    Ok(file)
}
