//! Descriptor-relative operations for Unix quarantine cleanup.
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
};

fn component(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.contains(&b'/') || matches!(bytes, b"." | b"..") {
        return Err(io::Error::other("invalid child"));
    }
    CString::new(bytes).map_err(io::Error::other)
}
pub(crate) fn open(parent: &File, name: &OsStr) -> io::Result<File> {
    let name = component(name)?;
    // SAFETY: both arguments live through openat; a successful fd is newly owned.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(crate) fn unlink(parent: &File, name: &OsStr, dir: bool) -> io::Result<()> {
    let name = component(name)?;
    let flags = if dir { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: parent and the NUL-terminated child name remain live.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Stream(*mut libc::DIR);
impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: Stream exclusively owns a successful fdopendir result.
        unsafe {
            libc::closedir(self.0);
        }
    }
}
pub(crate) fn visit<E: From<io::Error>>(
    dir: &File,
    mut child: impl FnMut(&OsStr, bool) -> Result<(), E>,
) -> Result<(), E> {
    let copy = dir.try_clone()?;
    // SAFETY: transfer ownership of the duplicate only on success.
    let raw = unsafe { libc::fdopendir(copy.as_raw_fd()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    std::mem::forget(copy);
    let stream = Stream(raw);
    loop {
        // SAFETY: exclusive stream; use d_name only until the next readdir.
        let entry = unsafe { libc::readdir(stream.0) };
        // A premature EOF leaves entries behind and AT_REMOVEDIR fails closed.
        if entry.is_null() {
            return Ok(());
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let mut stat = std::mem::MaybeUninit::uninit();
        // SAFETY: stat is initialized only on success; name belongs to stream.
        if unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let kind = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
        if !matches!(kind, libc::S_IFDIR | libc::S_IFREG) {
            return Err(io::Error::other("unsafe quarantine entry").into());
        }
        child(OsStr::from_bytes(name.to_bytes()), kind == libc::S_IFDIR)?;
    }
}
