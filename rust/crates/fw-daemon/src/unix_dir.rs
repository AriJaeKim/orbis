//! Descriptor-relative operations for Unix file staging and quarantine cleanup.
use std::{
    ffi::{CStr, CString, OsStr, OsString},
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
const CHILD_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
const DIRECTORY_FLAGS: libc::c_int = libc::O_DIRECTORY | CHILD_FLAGS;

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
    open_child(parent, name, DIRECTORY_FLAGS)
}

pub(crate) fn open_regular(parent: &File, name: &OsStr) -> io::Result<File> {
    let file = open_child(parent, name, CHILD_FLAGS)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected regular file"));
    }
    Ok(file)
}

#[allow(unsafe_code, reason = "opens relative to a held directory through openat")]
fn open_child(parent: &File, name: &OsStr, flags: libc::c_int) -> io::Result<File> {
    let name = component(name)?;
    // SAFETY: both arguments live through openat; a successful fd is newly owned.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh owned descriptor, transferred exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Stage and publish relative to one descriptor, even if an ancestor is renamed.
pub(crate) fn atomic_private_checked(
    parent: &Path,
    name: &OsStr,
    bytes: &[u8],
    mut validate: impl FnMut() -> io::Result<()>,
    published: &mut bool,
) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    let dir = open_root(parent)?;
    use rustix::fs::{Mode, OFlags, openat, renameat};
    let target = component(name)?;
    let temp = format!(".fw-{}.tmp", crate::storage::nonce()?);
    let source = component(OsStr::new(&temp))?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut file = File::from(openat(
        &dir,
        source.as_c_str(),
        flags,
        Mode::RUSR | Mode::WUSR,
    )?);
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        let pinned = dir.metadata()?;
        let current = open_root(parent)?.metadata()?;
        if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) {
            return Err(io::Error::other("media directory replaced"));
        }
        validate()?;
        renameat(&dir, source.as_c_str(), &dir, target.as_c_str())?;
        *published = true;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlink(&dir, OsStr::new(&temp), &file);
    }
    result?;
    dir.sync_all()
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
#[allow(unsafe_code, reason = "reads the mount identity through libc")]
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

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
pub(crate) fn rename_exclusive(_: &File, _: &OsStr, _: &OsStr) -> io::Result<()> {
    Err(io::Error::other("exclusive rename unsupported"))
}

// Never overwrite a replacement, including when rolling a raced rename back.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
#[allow(unsafe_code, reason = "renames without replacing through libc")]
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
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[allow(unsafe_code, reason = "removes relative to a held directory through unlinkat")]
pub(crate) fn unlink(parent: &File, name: &OsStr, pinned: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let name = component(name)?;
    let meta = pinned.metadata()?;
    let dir = meta.is_dir();
    // unlinkat takes a name. Recheck it relative to the same parent immediately
    // before unlinking, including after a long hash or recursive walk.
    let current = stat_child(parent, &name)?;
    if current.st_dev as u64 != meta.dev() || current.st_ino as u64 != meta.ino() {
        return Err(io::Error::other("quarantine entry replaced"));
    }
    let flags = if dir { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: parent and the NUL-terminated child name remain live.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) enum EntryKind {
    Dir,
    File,
    Symlink,
}

#[allow(unsafe_code, reason = "removes relative to a held directory through unlinkat")]
pub(crate) fn unlink_symlink(parent: &File, name: &OsStr) -> io::Result<()> {
    let name = component(name)?;
    if stat_child(parent, &name)?.st_mode & libc::S_IFMT != libc::S_IFLNK {
        return Err(io::Error::other("symlink entry changed"));
    }
    // SAFETY: parent and the NUL-terminated child name remain live; flags=0 never removes dirs or follows symlinks.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[allow(unsafe_code, reason = "reads metadata through fstatat")]
fn stat_child(parent: &File, name: &CStr) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: both arguments live through fstatat, which initializes stat on success.
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded.
    Ok(unsafe { stat.assume_init() })
}

struct Stream(*mut libc::DIR);
impl Drop for Stream {
    #[allow(unsafe_code, reason = "closes the owned directory stream")]
    fn drop(&mut self) {
        // SAFETY: Stream exclusively owns a successful fdopendir result.
        unsafe {
            libc::closedir(self.0);
        }
    }
}
// Finish reading and close DIR before the caller mutates this directory.
#[allow(unsafe_code, reason = "reads directory entries through readdir")]
pub(crate) fn entries<E: From<io::Error>>(
    dir: &File,
    mut charge: impl FnMut() -> Result<(), E>,
) -> Result<Vec<(OsString, bool)>, E> {
    let mut children = Vec::new();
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
            return Ok(children);
        }
        // SAFETY: the non-null entry owns a terminated name valid until readdir/closedir.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        charge()?;
        let kind = stat_child(dir, name)?.st_mode & libc::S_IFMT;
        if !matches!(kind, libc::S_IFDIR | libc::S_IFREG) {
            return Err(io::Error::other("unsafe quarantine entry").into());
        }
        children.push((
            OsStr::from_bytes(name.to_bytes()).to_owned(),
            kind == libc::S_IFDIR,
        ));
    }
}

#[allow(unsafe_code, reason = "reads directory entries through readdir")]
pub(crate) fn graveyard_entries<E: From<io::Error>>(
    dir: &File,
    mut charge: impl FnMut() -> Result<(), E>,
) -> Result<Vec<(OsString, EntryKind)>, E> {
    let mut children = Vec::new();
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
        if entry.is_null() {
            return Ok(children);
        }
        // SAFETY: the non-null entry owns a terminated name valid until readdir/closedir.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        charge()?;
        let kind = match stat_child(dir, name)?.st_mode & libc::S_IFMT {
            libc::S_IFDIR => EntryKind::Dir,
            libc::S_IFREG => EntryKind::File,
            libc::S_IFLNK => EntryKind::Symlink,
            _ => return Err(io::Error::other("unsafe quarantine entry").into()),
        };
        children.push((OsStr::from_bytes(name.to_bytes()).to_owned(), kind));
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

#[cfg(test)]
#[test]
fn worktree_unlink_rejects_name_swapped_after_open() {
    let root = std::env::temp_dir().join(format!("orbis-unlink-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let parent = probe(&root).unwrap();
    let name = OsStr::new("child");
    let child = root.join(name);
    std::fs::write(&child, "original").unwrap();
    let pinned = open_regular(&parent, name).unwrap();
    std::fs::rename(&child, root.join("old")).unwrap();
    std::fs::write(&child, "replacement").unwrap();
    assert!(unlink(&parent, name, &pinned).is_err());
    assert_eq!(std::fs::read(&child).unwrap(), b"replacement");
    unlink(&parent, OsStr::new("old"), &pinned).unwrap();
    std::fs::remove_file(child).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[cfg(test)]
#[test]
fn unix_dir_staging_is_private_and_replaces_only_the_named_entry() {
    fn atomic_private(parent: &Path, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
        atomic_private_checked(parent, name, bytes, || Ok(()), &mut false)
    }
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("orbis-stage-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let target = root.join("media");
    let other = root.join("other");
    atomic_private(&root, OsStr::new("other"), b"unchanged").unwrap();
    symlink(&other, &target).unwrap();
    atomic_private(&root, OsStr::new("media"), b"payload").unwrap();
    assert_eq!(std::fs::read(&other).unwrap(), b"unchanged");
    assert_eq!(std::fs::read(&target).unwrap(), b"payload");
    assert_eq!(
        target.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(atomic_private(&root, OsStr::new("../escape"), b"x").is_err());
    assert!(atomic_private(&root, OsStr::new("."), b"x").is_err());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
    std::fs::remove_file(target).unwrap();
    std::fs::remove_file(other).unwrap();
    std::fs::remove_dir(root).unwrap();
}
