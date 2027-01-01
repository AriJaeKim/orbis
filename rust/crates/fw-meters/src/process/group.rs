//! Unix signal calls for [`super::ChildGuard`]. Policy lives in `stop.rs`.
#![allow(unsafe_code, reason = "audited FFI module: sends signals through libc")]

/// Sends `SIGTERM` to one process. The caller must own `pid` as an unreaped child.
pub(super) fn terminate_process(pid: u32) -> bool {
    let Some(pid) = positive_pid(pid) else {
        return false;
    };
    // SAFETY: plain value arguments. `pid > 0` targets one process, and the caller's
    // unreaped child keeps that PID from being reused.
    unsafe { libc::kill(pid, libc::SIGTERM) == 0 }
}

/// True only when the kernel confirms that process group `pgid` has no members.
pub(super) fn is_gone(pgid: u32) -> bool {
    let Some(pgid) = positive_pid(pgid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the group exists. `pgid > 0`.
    let sent = unsafe { libc::kill(-pgid, 0) };
    sent == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn positive_pid(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|&pid| pid > 0)
}
