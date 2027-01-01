//! Process containment for user scripts.
//!
//! On Windows the child is created suspended and, before its first instruction, put in a
//! job with memory and process-count limits, stripped of token privileges, and lowered to
//! at most Medium integrity (Low for a read-only script). Every step is checked, and a
//! failed step kills the child, so the returned mode describes what is in force.
//!
//! What this does not do: it adds no restricting SIDs or AppContainer, a Low integrity
//! process can still read the user's files, and nothing here blocks the network.

use super::ChildGuard;
use std::io;
use std::process::Command;

/// Job limits, no token privileges, Low integrity: writes to the user's files are refused.
#[cfg(windows)]
const MODE_LOW_INTEGRITY: &str = "windows_job_low_integrity";
/// Job limits and no token privileges, at Medium integrity: the user's files are writable.
#[cfg(windows)]
const MODE_NO_PRIVILEGES: &str = "windows_job_no_privileges";
/// The tree is killed as one unit. Memory, process count and files are not limited.
#[cfg(not(windows))]
const MODE_PROCESS_TREE_ONLY: &str = "process_tree_only";

impl ChildGuard {
    /// [`Self::spawn_in_tree`] under the limits of this module. Returns the guard and the
    /// name of the enforcement in force, which is one of the `MODE_*` values.
    ///
    /// `memory_limit_bytes` caps committed memory of the whole tree and `max_processes` its
    /// live process count. `read_only` asks for Low integrity. Off Windows all three are
    /// ignored and the mode says so.
    pub fn spawn_sandboxed(
        cmd: &mut Command,
        memory_limit_bytes: usize,
        max_processes: u32,
        read_only: bool,
    ) -> io::Result<(Self, &'static str)> {
        #[cfg(windows)]
        {
            let guard = Self::spawn_in_windows_job(cmd, |job, child| {
                job.limit(memory_limit_bytes, max_processes)?;
                job.assign(child)?;
                token::restrict(child, read_only)
            })?;
            let mode = if read_only { MODE_LOW_INTEGRITY } else { MODE_NO_PRIVILEGES };
            Ok((guard, mode))
        }
        #[cfg(not(windows))]
        {
            let _ = (memory_limit_bytes, max_processes, read_only);
            Ok((Self::spawn_in_tree(cmd)?, MODE_PROCESS_TREE_ONLY))
        }
    }
}

/// Restrictions on the primary token of a child that has not run yet.
#[cfg(windows)]
#[allow(unsafe_code, reason = "audited FFI module: lowers the child token through Win32")]
mod token {
    use std::ffi::c_void;
    use std::io;
    use std::mem::{offset_of, size_of};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use std::ptr;

    type Handle = *mut c_void;

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
    const TOKEN_ADJUST_DEFAULT: u32 = 0x0080;
    /// `TOKEN_INFORMATION_CLASS::TokenPrivileges`.
    const TOKEN_PRIVILEGES_CLASS: i32 = 3;
    /// `TOKEN_INFORMATION_CLASS::TokenIntegrityLevel`.
    const TOKEN_INTEGRITY_LEVEL_CLASS: i32 = 25;
    const SE_PRIVILEGE_REMOVED: u32 = 0x0004;
    /// `SeChangeNotifyPrivilege`, a fixed LUID. Without it every parent folder of a path
    /// needs traverse access, which breaks opening ordinary files.
    const SE_CHANGE_NOTIFY_LUID: (u32, i32) = (23, 0);
    const SE_GROUP_INTEGRITY: u32 = 0x0020;
    const SID_REVISION: u8 = 1;
    /// `SECURITY_MANDATORY_LABEL_AUTHORITY`.
    const MANDATORY_LABEL_AUTHORITY: [u8; 6] = [0, 0, 0, 0, 0, 16];
    pub(super) const LOW_INTEGRITY_RID: u32 = 0x1000;
    pub(super) const MEDIUM_INTEGRITY_RID: u32 = 0x2000;
    /// Windows defines fewer than 40 privileges.
    const MAX_PRIVILEGES: usize = 64;

    /// `LUID_AND_ATTRIBUTES`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Privilege {
        luid_low: u32,
        luid_high: i32,
        attributes: u32,
    }

    /// `TOKEN_PRIVILEGES` with a fixed-size list.
    #[repr(C)]
    struct Privileges {
        count: u32,
        list: [Privilege; MAX_PRIVILEGES],
    }

    /// `SID` with one sub-authority, the form of every integrity level.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct IntegritySid {
        revision: u8,
        sub_authority_count: u8,
        authority: [u8; 6],
        rid: u32,
    }

    /// `TOKEN_MANDATORY_LABEL`.
    #[repr(C)]
    struct MandatoryLabel {
        sid: *mut c_void,
        attributes: u32,
    }

    /// A label as Windows returns it, followed by the SID it points to.
    #[repr(C)]
    struct LabelWithSid {
        label: MandatoryLabel,
        storage: IntegritySid,
    }

    const _: () = assert!(size_of::<Privilege>() == 12);
    const _: () = assert!(size_of::<IntegritySid>() == 12);

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
        fn GetTokenInformation(
            token: Handle,
            class: i32,
            info: *mut c_void,
            len: u32,
            returned: *mut u32,
        ) -> i32;
        fn SetTokenInformation(token: Handle, class: i32, info: *const c_void, len: u32) -> i32;
        fn AdjustTokenPrivileges(
            token: Handle,
            disable_all: i32,
            new_state: *const Privileges,
            previous_len: u32,
            previous: *mut Privileges,
            returned: *mut u32,
        ) -> i32;
    }

    /// Permanently removes every privilege except path traversal and lowers integrity,
    /// then reads both back. The child must still be suspended.
    pub(super) fn restrict(child: &Child, low_integrity: bool) -> io::Result<()> {
        let token = open(child)?;
        remove_privileges(&token)?;
        let ceiling = if low_integrity { LOW_INTEGRITY_RID } else { MEDIUM_INTEGRITY_RID };
        if integrity_rid(&token)? > ceiling {
            set_integrity(&token, ceiling)?;
        }
        if integrity_rid(&token)? > ceiling || !removable_privileges(&token)?.is_empty() {
            return Err(io::Error::other("child token kept rights it should have lost"));
        }
        Ok(())
    }

    fn open(child: &Child) -> io::Result<OwnedHandle> {
        let mut raw = ptr::null_mut();
        let access = TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES | TOKEN_ADJUST_DEFAULT;
        // SAFETY: `child` owns a live process handle; `raw` is a valid out pointer.
        check(unsafe { OpenProcessToken(child.as_raw_handle(), access, &mut raw) })?;
        // SAFETY: the call succeeded, so `raw` is a valid, uniquely owned handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    /// The token's privileges other than path traversal, marked for removal.
    fn removable_privileges(token: &OwnedHandle) -> io::Result<Vec<Privilege>> {
        let mut held = Privileges { count: 0, list: [Privilege::default(); MAX_PRIVILEGES] };
        query(token, TOKEN_PRIVILEGES_CLASS, &mut held)?;
        let listed = held
            .list
            .get(..held.count as usize)
            .ok_or_else(|| io::Error::other("token lists too many privileges"))?;
        Ok(listed
            .iter()
            .filter(|p| (p.luid_low, p.luid_high) != SE_CHANGE_NOTIFY_LUID)
            .map(|p| Privilege { attributes: SE_PRIVILEGE_REMOVED, ..*p })
            .collect())
    }

    fn remove_privileges(token: &OwnedHandle) -> io::Result<()> {
        let removed = removable_privileges(token)?;
        let mut state = Privileges {
            count: removed.len() as u32,
            list: [Privilege::default(); MAX_PRIVILEGES],
        };
        state.list[..removed.len()].copy_from_slice(&removed);
        // SAFETY: the token was opened with adjust access; `state` holds `count` entries and
        // outlives the call; null previous-state pointers with length 0 are allowed.
        check(unsafe {
            AdjustTokenPrivileges(token.as_raw_handle(), 0, &state, 0, ptr::null_mut(), ptr::null_mut())
        })
    }

    fn set_integrity(token: &OwnedHandle, rid: u32) -> io::Result<()> {
        let mut sid = IntegritySid {
            revision: SID_REVISION,
            sub_authority_count: 1,
            authority: MANDATORY_LABEL_AUTHORITY,
            rid,
        };
        let label = MandatoryLabel {
            sid: ptr::from_mut(&mut sid).cast(),
            attributes: SE_GROUP_INTEGRITY,
        };
        // SAFETY: `label` is a `TOKEN_MANDATORY_LABEL` whose SID pointer refers to the live,
        // well-formed `sid`; the length covers `label` exactly. The call only reads both.
        check(unsafe {
            SetTokenInformation(
                token.as_raw_handle(),
                TOKEN_INTEGRITY_LEVEL_CLASS,
                ptr::from_ref(&label).cast(),
                size_of::<MandatoryLabel>() as u32,
            )
        })
    }

    fn integrity_rid(token: &OwnedHandle) -> io::Result<u32> {
        let mut found = LabelWithSid {
            label: MandatoryLabel { sid: ptr::null_mut(), attributes: 0 },
            storage: IntegritySid::default(),
        };
        query(token, TOKEN_INTEGRITY_LEVEL_CLASS, &mut found)?;
        // Windows writes the SID right after the label, which is where `storage` is.
        let expected = ptr::from_ref(&found).addr() + offset_of!(LabelWithSid, storage);
        let sid = found.storage;
        if found.label.sid.addr() == expected
            && sid.sub_authority_count == 1
            && sid.authority == MANDATORY_LABEL_AUTHORITY
        {
            Ok(sid.rid)
        } else {
            Err(io::Error::other("unexpected integrity label layout"))
        }
    }

    fn query<T>(token: &OwnedHandle, class: i32, info: &mut T) -> io::Result<()> {
        let mut returned = 0;
        // SAFETY: the token is live with query access; `info` is writable for exactly the
        // given length, and both callers pass a plain C layout valid for any bytes.
        check(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                class,
                ptr::from_mut(info).cast(),
                size_of::<T>() as u32,
                &mut returned,
            )
        })
    }

    fn check(ok: i32) -> io::Result<()> {
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// The child's integrity level and its privileges other than path traversal.
    #[cfg(test)]
    pub(super) fn inspect(child: &Child) -> io::Result<(u32, usize)> {
        let token = open(child)?;
        Ok((integrity_rid(&token)?, removable_privileges(&token)?.len()))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const ROOMY_BYTES: usize = 512 * 1024 * 1024;
    const TIGHT_BYTES: usize = 32 * 1024 * 1024;
    const PROCESSES: u32 = 8;
    const EXIT_WAIT: Duration = Duration::from_secs(20);
    const POLL: Duration = Duration::from_millis(10);

    fn cmd_exe(line: &str) -> Command {
        let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let mut cmd = Command::new(root.join("System32").join("cmd.exe"));
        cmd.args(["/d", "/c", line])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    fn exit_code(guard: &mut ChildGuard) -> Option<i32> {
        let deadline = Instant::now() + EXIT_WAIT;
        while Instant::now() < deadline {
            if let Some(status) = guard.try_wait_exited().unwrap() {
                return status.code();
            }
            std::thread::sleep(POLL);
        }
        None
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fw-sandbox-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn child_token_loses_privileges_and_integrity() {
        for (read_only, rid, mode) in [
            (true, token::LOW_INTEGRITY_RID, MODE_LOW_INTEGRITY),
            (false, token::MEDIUM_INTEGRITY_RID, MODE_NO_PRIVILEGES),
        ] {
            let mut cmd = cmd_exe("ping -n 60 127.0.0.1");
            let (guard, reported) =
                ChildGuard::spawn_sandboxed(&mut cmd, ROOMY_BYTES, PROCESSES, read_only).unwrap();
            assert_eq!(reported, mode);
            let (actual, privileges) = token::inspect(&guard.child).unwrap();
            assert!(actual <= rid, "{actual:#x}");
            assert_eq!(privileges, 0);
        }
    }

    #[test]
    fn read_only_child_cannot_write_user_files_and_a_writer_can() {
        let dir = scratch("write");
        for (read_only, written) in [(true, false), (false, true)] {
            let mut cmd = cmd_exe("echo x>out.txt");
            cmd.current_dir(&dir);
            let out = dir.join("out.txt");
            let _ = std::fs::remove_file(&out);
            let (mut guard, _) =
                ChildGuard::spawn_sandboxed(&mut cmd, ROOMY_BYTES, PROCESSES, read_only).unwrap();
            let code = exit_code(&mut guard);
            assert_eq!(out.exists(), written, "read_only {read_only}, exit {code:?}");
            assert_eq!(code == Some(0), written);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn process_limit_stops_a_child_from_starting_another() {
        // The outer `cmd` is the only process allowed at a limit of 1.
        for (limit, works) in [(1, false), (PROCESSES, true)] {
            let mut cmd = cmd_exe("cmd.exe /d /c exit 0");
            let (mut guard, _) =
                ChildGuard::spawn_sandboxed(&mut cmd, ROOMY_BYTES, limit, true).unwrap();
            assert_eq!(exit_code(&mut guard) == Some(0), works, "limit {limit}");
        }
    }

    /// Runs in the child started by the memory test, and does nothing in a normal run.
    #[test]
    fn memory_hog_child() {
        if std::env::var_os("SANDBOX_TEST_HOG").is_some() {
            let block = vec![1_u8; 2 * TIGHT_BYTES];
            assert_eq!(std::hint::black_box(&block)[TIGHT_BYTES], 1);
        }
    }

    #[test]
    fn memory_limit_fails_an_oversized_allocation() {
        for (limit, works) in [(TIGHT_BYTES, false), (ROOMY_BYTES, true)] {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "process::sandbox::tests::memory_hog_child", "--test-threads=1"])
                .env("SANDBOX_TEST_HOG", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let (mut guard, _) =
                ChildGuard::spawn_sandboxed(&mut cmd, limit, PROCESSES, true).unwrap();
            assert_eq!(exit_code(&mut guard) == Some(0), works, "limit {limit}");
        }
    }
}
