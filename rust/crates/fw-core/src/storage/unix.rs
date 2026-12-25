use super::*;
use std::{
    ffi::CString,
    fs::OpenOptions,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
};
fn name(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| unsafe_path())
}
pub(super) fn root(p: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(p)
}
pub(super) fn open(parent: &File, leaf: &str, mode: Mode) -> io::Result<File> {
    let flags = match mode {
        Mode::Directory | Mode::DirPin => libc::O_RDONLY | libc::O_DIRECTORY,
        Mode::Read | Mode::Probe | Mode::Cleanup | Mode::Rotate => libc::O_RDONLY,
        Mode::Append => libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT,
        Mode::Stage | Mode::Legacy => libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        Mode::Sidecar => libc::O_RDWR | libc::O_CREAT,
    };
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name(leaf)?.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0o600 as libc::c_int,
        )
    };
    if fd < 0 {
        let e = io::Error::last_os_error();
        Err(if e.raw_os_error() == Some(libc::ELOOP) {
            unsafe_path()
        } else {
            e
        })
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}
pub(super) fn id(file: &File, dir: bool) -> io::Result<(u64, u64)> {
    let m = file.metadata()?;
    if m.ino() == 0
        || if dir {
            !m.is_dir()
        } else {
            !m.is_file() || m.nlink() != 1
        }
    {
        return Err(unsafe_path());
    }
    Ok((m.dev(), m.ino()))
}
fn ok(code: i32) -> io::Result<()> {
    if code < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
pub(super) fn rename(parent: &File, src: &str, _: &File, dst: &str) -> io::Result<()> {
    ok(unsafe {
        libc::renameat(
            parent.as_raw_fd(),
            name(src)?.as_ptr(),
            parent.as_raw_fd(),
            name(dst)?.as_ptr(),
        )
    })
}
#[cfg(test)]
thread_local! { static FAIL_UNLINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

pub(super) fn remove(parent: &File, src: &str, _: &File) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_UNLINK.replace(false) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    ok(unsafe { libc::unlinkat(parent.as_raw_fd(), name(src)?.as_ptr(), 0) })
}
pub(super) fn restore_staged(parent: &File, stage: &str, dst: &str) -> io::Result<()> {
    let fd = parent.as_raw_fd();
    let src = name(stage)?;
    let dst = name(dst)?;
    #[cfg(target_os = "linux")]
    let renamed = ok(unsafe {
        libc::syscall(libc::SYS_renameat2, fd, src.as_ptr(), fd, dst.as_ptr(), libc::RENAME_NOREPLACE) as i32
    });
    #[cfg(target_os = "macos")]
    let renamed = ok(unsafe {
        libc::renameatx_np(fd, src.as_ptr(), fd, dst.as_ptr(), libc::RENAME_EXCL)
    });
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    match renamed {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::ENOTSUP | libc::EINVAL)) => {}
        result => return result,
    }
    ok(unsafe { libc::linkat(fd, src.as_ptr(), fd, dst.as_ptr(), 0) })?;
    ok(unsafe { libc::unlinkat(fd, src.as_ptr(), 0) })
}

pub(super) fn try_lock(file: &File) -> io::Result<()> {
    ok(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) })
}
pub(super) fn unlock(file: &File) -> io::Result<()> {
    ok(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) })
}
/// `/proc/<pid>/stat` field 22 (starttime) counted from field 3, the first after `comm`.
#[cfg(target_os = "linux")]
const STAT_STARTTIME_AFTER_COMM: usize = 19;
#[cfg(target_os = "linux")]
pub(super) fn start_time_s(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let ticks: u64 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(STAT_STARTTIME_AFTER_COMM)?
        .parse()
        .ok()?;
    let boot: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|&hz| hz > 0)?;
    boot.checked_add(ticks / hz).filter(|&s| s > 0)
}
#[cfg(target_os = "macos")]
pub(super) fn start_time_s(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let len = i32::try_from(size_of_val(&info)).ok()?;
    // SAFETY: PROC_PIDTBSDINFO fills exactly one proc_bsdinfo. Never read
    // a partial result or infer PID reuse when the process isn't visible.
    let written = unsafe {
        libc::proc_pidinfo(
            i32::try_from(pid).ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            len,
        )
    };
    if written != len {
        return None;
    }
    // SAFETY: the kernel returned the full structure above.
    let info = unsafe { info.assume_init() };
    (info.pbi_pid == pid && info.pbi_start_tvsec > 0).then_some(info.pbi_start_tvsec)
}

/// Unknown on unsupported platforms, so reuse is never inferred.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn start_time_s(_: u32) -> Option<u64> {
    None
}
pub(super) fn dead(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|pid| {
        pid > 0
            && unsafe { libc::kill(pid, 0) } < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    })
}
#[cfg(target_os = "linux")]
pub(super) fn host() -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let ns = std::fs::read_link("/proc/self/ns/pid").ok()?;
    let inode = ns.to_str()?.strip_prefix("pid:[")?.strip_suffix(']')?;
    if !inode.bytes().all(|c| c.is_ascii_digit()) || inode.is_empty() {
        return None;
    }
    Some(format!("Linux:{}:{inode}", boot.trim()))
}
#[cfg(target_os = "linux")]
pub(super) fn local(dir: &File, _: &Path) -> bool {
    let Ok(m) = dir.metadata() else { return false };
    let dev = format!("{}:{}", libc::major(m.dev()), libc::minor(m.dev()));
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    let mut matches = mounts.lines().filter_map(|line| {
        let (head, tail) = line.split_once(" - ")?;
        (head.split_whitespace().nth(2) == Some(dev.as_str()))
            .then(|| tail.split_whitespace().next())
            .flatten()
    });
    matches.next().is_some_and(|kind| {
        matches!(
            kind,
            "ext2" | "ext3" | "ext4" | "xfs" | "btrfs" | "tmpfs" | "f2fs" | "bcachefs" | "zfs"
        ) && matches.all(|k| k == kind)
    })
}
#[cfg(target_os = "macos")]
pub(super) fn host() -> Option<String> {
    let mut boot: libc::timeval = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of_val(&boot);
    if unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            (&mut boot as *mut libc::timeval).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || size != std::mem::size_of_val(&boot)
        || boot.tv_sec <= 0
        || !(0..1_000_000).contains(&boot.tv_usec)
    {
        return None;
    }
    Some(format!("Darwin:{}:{}", boot.tv_sec, boot.tv_usec))
}
#[cfg(target_os = "macos")]
pub(super) fn local(dir: &File, _: &Path) -> bool {
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    unsafe {
        libc::fstatfs(dir.as_raw_fd(), &mut st) == 0
            && st.f_flags & libc::MNT_LOCAL as u32 != 0
            && matches!(
                std::ffi::CStr::from_ptr(st.f_fstypename.as_ptr()).to_bytes(),
                b"apfs" | b"hfs"
            )
    }
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn host() -> Option<String> {
    None
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn local(_: &File, _: &Path) -> bool {
    false
}

#[cfg(test)]
mod estop_tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn estop_restore_staged_directory_never_overwrites() {
        use std::fs;
        let root = std::env::temp_dir().join(unique_token().unwrap());
        fs::create_dir(&root).unwrap();
        let parent = File::open(&root).unwrap();
        fs::create_dir(root.join("stage")).unwrap();
        fs::create_dir(root.join("dst")).unwrap();
        assert_eq!(restore_staged(&parent, "stage", "dst").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        fs::remove_dir(root.join("dst")).unwrap();
        restore_staged(&parent, "stage", "dst").unwrap();
        assert!(!root.join("stage").exists());
        fs::remove_dir(root.join("dst")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn estop_unlink_failure_restores_manual_and_latch_markers() {
        use std::fs;
        let root = fs::canonicalize(std::env::temp_dir()).unwrap().join(unique_token().unwrap());
        fs::create_dir(&root).unwrap();
        let dir = VerifiedDir::strict(&root).unwrap();
        for marker in ["ESTOP", ".daemon.estop-latch"] {
            fs::write(root.join(marker), b"paused").unwrap();
            FAIL_UNLINK.set(true);
            let result = dir.remove_if_present_checked(marker, 6, |_| Ok(()));
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(fs::read(root.join(marker)).unwrap(), b"paused");
            fs::remove_file(root.join(marker)).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }
}
