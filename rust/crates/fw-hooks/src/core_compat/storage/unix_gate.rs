//! POSIX `openat`/`fstatat`/`renameat` implementation of [`VerifiedDir`].

use super::*;
use std::path::Component;

pub(super) fn open_verified_dir_platform(path: &Path) -> io::Result<VerifiedDir> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    fn posix_dir_ok(fd: libc::c_int) -> io::Result<()> {
        // SAFETY: `stat` holds only integers, so all-zero bytes are a valid value.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `st` is a writable `stat`. Callers pass the descriptor of a live `VerifiedDir`.
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if st.st_ino == 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unverified gate storage object",
            ));
        }
        Ok(())
    }

    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_DIRECTORY;
    let root_c = CString::new("/").unwrap();
    // SAFETY: `root_c` is a live NUL-terminated string. Without `O_CREAT` no mode is read.
    let root_fd = unsafe { libc::open(root_c.as_ptr(), flags) };
    if root_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut dir = VerifiedDir { fd: root_fd };
    posix_dir_ok(dir.fd)?;

    for comp in path.components() {
        if let Component::Normal(name) = comp {
            let c_name = CString::new(name.as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
            // SAFETY: `dir` keeps its descriptor open and `c_name` is a live NUL-terminated
            // string. Without `O_CREAT` no mode is read.
            let next = unsafe { libc::openat(dir.fd, c_name.as_ptr(), flags) };
            if next < 0 {
                return Err(io::Error::last_os_error());
            }
            dir = VerifiedDir { fd: next };
            posix_dir_ok(dir.fd)?;
        }
    }
    Ok(dir)
}

impl VerifiedDir {
    fn verify_leaf(&self, name: &str, identity: (u64, u64)) -> io::Result<()> {
        match self.leaf(name)? {
            Some((id, _)) if id == identity => Ok(()),
            _ => Err(io::Error::other("gate storage file changed")),
        }
    }

    pub fn append_rotating(
        &self,
        name: &str,
        keep: &str,
        limit: usize,
        text: &str,
    ) -> io::Result<()> {
        use std::ffi::CString;
        use std::os::unix::io::FromRawFd;
        validate_component(name)?;
        validate_component(keep)?;
        if name == keep {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid gate log rotation settings",
            ));
        }
        let c_name = CString::new(name).unwrap();
        let c_keep = CString::new(keep).unwrap();

        if let Some((cur_id, cur_size)) = self.leaf(name)? {
            if cur_size > limit as u64 {
                // SAFETY: `self` keeps its descriptor open and `c_name` is a live NUL-terminated string.
                let rfd = unsafe {
                    libc::openat(
                        self.fd,
                        c_name.as_ptr(),
                        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                        0o600,
                    )
                };
                if rfd < 0 {
                    return Err(io::Error::last_os_error());
                }
                let rotate_res = (|| -> io::Result<()> {
                    // SAFETY: `stat` holds only integers, so all-zero bytes are a valid value.
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    // SAFETY: `rfd` stays open until this closure returns and `st` is a writable `stat`.
                    if unsafe { libc::fstat(rfd, &mut st) } != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let (id, _) = Self::posix_leaf_info(&st)?;
                    if id != cur_id {
                        return Err(io::Error::other("gate log changed before rotation"));
                    }
                    let _ = self.leaf(keep)?;
                    self.verify_leaf(name, id)?;
                    // SAFETY: `self` keeps its descriptor open, and `c_name` and `c_keep` are live
                    // NUL-terminated strings that the call only reads.
                    if unsafe { libc::renameat(self.fd, c_name.as_ptr(), self.fd, c_keep.as_ptr()) }
                        != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                })();
                // SAFETY: `rfd` came from `openat` above, has no other owner, and is not used again.
                unsafe { libc::close(rfd) };
                rotate_res?;
            }
        }

        // SAFETY: `self` keeps its descriptor open and `c_name` is a live NUL-terminated
        // string. `O_CREAT` gets its mode argument.
        let afd = unsafe {
            libc::openat(
                self.fd,
                c_name.as_ptr(),
                libc::O_WRONLY
                    | libc::O_CREAT
                    | libc::O_APPEND
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK,
                0o600,
            )
        };
        if afd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` just returned this non-negative descriptor and nothing else owns
        // it, so `file` becomes its only owner.
        let mut file = unsafe { File::from_raw_fd(afd) };
        // SAFETY: `stat` holds only integers, so all-zero bytes are a valid value.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `file` keeps `afd` open and `st` is a writable `stat`.
        if unsafe { libc::fstat(afd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let (id, _) = Self::posix_leaf_info(&st)?;
        self.verify_leaf(name, id)?;
        file.write_all(text.as_bytes())
    }
}
