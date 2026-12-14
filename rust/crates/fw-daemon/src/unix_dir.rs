//! Descriptor-relative operations for Unix quarantine cleanup.
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

fn component(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.contains(&b'/') || matches!(bytes, b"." | b"..") {
        return Err(io::Error::other("invalid child"));
    }
    CString::new(bytes).map_err(io::Error::other)
}
const DIRECTORY_FLAGS: libc::c_int =
    libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;

pub(crate) fn probe(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .read(true)
        .custom_flags(DIRECTORY_FLAGS)
        .open(path)
}

pub(crate) fn open_root(root: &Path) -> io::Result<File> {
    use std::path::Component;
    if !root.is_absolute() {
        return Err(io::Error::other("invalid root"));
    }
    let mut parent = probe(Path::new("/"))?;
    for part in root.components() {
        match part {
            Component::RootDir => (),
            Component::Normal(name) => parent = open_ancestor(&parent, name)?,
            _ => return Err(io::Error::other("invalid root")),
        }
    }
    Ok(parent)
}

// Ancestors may legitimately cross onto the volume containing the managed root.
pub(crate) fn open_ancestor(parent: &File, name: &OsStr) -> io::Result<File> {
    let name = component(name)?;
    // SAFETY: both arguments live through openat; a successful fd is newly owned.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | DIRECTORY_FLAGS,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh owned descriptor, transferred exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

// Linux bind mounts can share st_dev with their parent. Compare mount IDs
// on the actual open descriptors, failing closed when procfs is unavailable.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn mount(file: &File) -> io::Result<u64> {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    info.lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .and_then(|id| id.trim().parse().ok())
        .ok_or_else(|| io::Error::other("missing mount ID"))
}

#[cfg(target_vendor = "apple")]
fn mount(file: &File) -> io::Result<Vec<libc::c_char>> {
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: the descriptor is live and fstatfs initializes the buffer on success.
    if unsafe { libc::fstatfs(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatfs succeeded and initialized stat.
    Ok(unsafe { stat.assume_init() }.f_mntonname.to_vec())
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn mount(_: &File) -> io::Result<u64> {
    Err(io::Error::other("cannot verify mount boundary"))
}

pub(crate) fn same_mount(parent: &File, child: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if parent.metadata()?.dev() != child.metadata()?.dev() || mount(parent)? != mount(child)? {
        return Err(io::Error::other("quarantine crosses mount boundary"));
    }
    Ok(())
}

pub(crate) fn open(parent: &File, name: &OsStr) -> io::Result<File> {
    let child = open_ancestor(parent, name)?;
    same_mount(parent, &child)?;
    Ok(child)
}

// Never overwrite a replacement, including when rolling a raced rename back.
pub(crate) fn rename_exclusive(parent: &File, from: &OsStr, to: &OsStr) -> io::Result<()> {
    let from = component(from)?;
    let to = component(to)?;
    let fd = parent.as_raw_fd();
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: parent owns the live descriptor, and both component strings
    // are NUL-terminated and live until the synchronous call returns.
    let result =
        unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_NOREPLACE) };
    #[cfg(target_vendor = "apple")]
    // SAFETY: same live parent descriptor and NUL-terminated components as above.
    let result =
        unsafe { libc::renameatx_np(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    let result = {
        let _ = (fd, from, to);
        -1
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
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
        // SAFETY: the non-null entry owns a terminated name valid until readdir/closedir.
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
        // SAFETY: the successful fstatat initialized the entire result.
        let kind = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
        if !matches!(kind, libc::S_IFDIR | libc::S_IFREG) {
            return Err(io::Error::other("unsafe quarantine entry").into());
        }
        child(OsStr::from_bytes(name.to_bytes()), kind == libc::S_IFDIR)?;
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn worktree_walk_refuses_proc_mount() {
    let root = File::open("/").unwrap();
    assert!(open_ancestor(&root, OsStr::new("proc")).is_ok());
    assert!(open(&root, OsStr::new("proc")).is_err());
    assert!(same_mount(&root, &root).is_ok());
}
