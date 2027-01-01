//! Windows process containment using a kill-on-close Job Object.
#![allow(unsafe_code, reason = "audited FFI module: Win32 job objects, threads and waits")]

use std::ffi::c_void;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;
use std::ptr;
use std::time::Instant;

type Handle = *mut c_void;

const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
const THREAD_SUSPEND_RESUME: u32 = 0x0002;
const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
const STATUS_NO_MORE_ENTRIES: i32 = 0x8000_001Au32 as i32;
const ERROR_NO_MORE_FILES: i32 = 18;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x0000_0008;
const JOB_OBJECT_LIMIT_PROCESS_MEMORY: u32 = 0x0000_0100;
const JOB_OBJECT_LIMIT_JOB_MEMORY: u32 = 0x0000_0200;
/// A crash ends the process instead of waiting on an error dialog nobody will see.
const JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION: u32 = 0x0000_0400;
/// `JOBOBJECTINFOCLASS::JobObjectExtendedLimitInformation`.
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
/// `JOBOBJECTINFOCLASS::JobObjectBasicAccountingInformation`.
const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: i32 = 1;
/// `JOBOBJECTINFOCLASS::JobObjectBasicProcessIdList`.
const JOB_OBJECT_BASIC_PROCESS_ID_LIST: i32 = 3;
/// `SYNCHRONIZE`, needed to wait for a process to exit.
const SYNCHRONIZE: u32 = 0x0010_0000;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
/// `OpenProcess` error for a PID that no longer exists.
const ERROR_INVALID_PARAMETER: i32 = 87;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 0x0000_0102;
const WAIT_FAILED: u32 = u32::MAX;
/// Largest tree whose exit can be verified. A larger one is reported as unknown.
const MAX_TRACKED_PROCESSES: usize = 1_024;
/// Exit code given to processes killed through [`Job::terminate`].
const KILLED_EXIT_CODE: u32 = 1;

/// `THREADENTRY32`.
#[repr(C)]
#[derive(Default)]
struct ThreadEntry {
    size: u32,
    usage: u32,
    thread_id: u32,
    owner_process_id: u32,
    base_priority: i32,
    delta_priority: i32,
    flags: u32,
}

/// `JOBOBJECT_BASIC_LIMIT_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct BasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

/// `IO_COUNTERS`.
#[repr(C)]
#[derive(Default)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

/// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct ExtendedLimitInformation {
    basic_limit_information: BasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

/// `JOBOBJECT_BASIC_ACCOUNTING_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct BasicAccountingInformation {
    total_user_time: i64,
    total_kernel_time: i64,
    this_period_total_user_time: i64,
    this_period_total_kernel_time: i64,
    total_page_fault_count: u32,
    total_processes: u32,
    active_processes: u32,
    total_terminated_processes: u32,
}

/// `JOBOBJECT_BASIC_PROCESS_ID_LIST` with a fixed-size list.
#[repr(C)]
struct ProcessIdList {
    assigned_processes: u32,
    listed_processes: u32,
    process_ids: [usize; MAX_TRACKED_PROCESSES],
}

// Sizes from the Windows SDK headers; a layout slip fails the build, not the probe.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<ExtendedLimitInformation>() == 144);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<ExtendedLimitInformation>() == 112);
const _: () = assert!(size_of::<BasicAccountingInformation>() == 48);

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtGetNextThread(
        process_handle: Handle,
        thread_handle: Handle,
        desired_access: u32,
        handle_attributes: u32,
        flags: u32,
        new_thread_handle: *mut Handle,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
    fn QueryInformationJobObject(
        job: Handle,
        class: i32,
        info: *mut c_void,
        len: u32,
        returned: *mut u32,
    ) -> i32;
    fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
    fn IsProcessInJob(process: Handle, job: Handle, result: *mut i32) -> i32;
    fn WaitForSingleObject(handle: Handle, timeout_ms: u32) -> u32;
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
    fn Thread32First(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
    fn Thread32Next(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
    fn OpenThread(access: u32, inherit: i32, thread_id: u32) -> Handle;
    fn GetProcessIdOfThread(thread: Handle) -> u32;
    fn ResumeThread(thread: Handle) -> u32;
}

/// Outcome of waiting for tracked job members up to a deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WaitSummary {
    pub(super) running: u32,
    pub(super) failed: bool,
}

/// Handles to processes that were in a job, for waiting until they have exited.
pub(super) struct Members(Vec<OwnedHandle>);

impl Members {
    /// Waits until every process has exited or `deadline` passes. A process signals only
    /// after Windows has closed its files and sockets.
    pub(super) fn wait_exited(&self, deadline: Instant) -> WaitSummary {
        let mut running: u32 = 0;
        let mut failed = false;
        for process in &self.0 {
            let left_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            let left_ms = u32::try_from(left_ms).unwrap_or(u32::MAX - 1);
            // SAFETY: the owned handle is live and was opened with `SYNCHRONIZE`.
            match unsafe { WaitForSingleObject(process.as_raw_handle(), left_ms) } {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => running = running.saturating_add(1),
                WAIT_FAILED => failed = true,
                _ => failed = true,
            }
        }
        WaitSummary { running, failed }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
}

/// Sole owner of an anonymous job handle. Closing it terminates all job members.
pub(super) struct Job(OwnedHandle);

/// Enumerate the suspended child's sole initial thread directly in O(1) via
/// `NtGetNextThread` instead of a system-wide `CreateToolhelp32Snapshot`.
/// Returns `Ok(Some(thread))` when confirmed unique, `Ok(None)` if the syscall
/// is unsupported/denied so the caller can fall back, or `Err` on a violated
/// invariant (0 or >1 threads).
fn open_sole_initial_thread_nt(child: &Child) -> io::Result<Option<OwnedHandle>> {
    let mut first: Handle = ptr::null_mut();
    // SAFETY: `child.as_raw_handle()` is a live process handle owned by `child`;
    // `thread_handle` may be null to request the first thread; `first` is a valid out-pointer.
    let status = unsafe {
        NtGetNextThread(
            child.as_raw_handle(),
            ptr::null_mut(),
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            0,
            &mut first,
        )
    };
    if status == STATUS_NO_MORE_ENTRIES {
        return Err(io::Error::other("suspended child has no initial thread"));
    }
    if status < 0 || first.is_null() {
        return Ok(None);
    }
    // SAFETY: `NtGetNextThread` succeeded and returned a uniquely owned thread handle.
    let first = unsafe { OwnedHandle::from_raw_handle(first) };

    let mut second: Handle = ptr::null_mut();
    // SAFETY: both `child` and `first` are live handles; `second` is a valid out-pointer.
    let next_status = unsafe {
        NtGetNextThread(
            child.as_raw_handle(),
            first.as_raw_handle(),
            THREAD_QUERY_LIMITED_INFORMATION,
            0,
            0,
            &mut second,
        )
    };
    if next_status >= 0 {
        if !second.is_null() {
            // SAFETY: `NtGetNextThread` succeeded and returned a uniquely owned handle to close.
            let _ = unsafe { OwnedHandle::from_raw_handle(second) };
        }
        return Err(io::Error::other("suspended child has multiple threads"));
    }
    if next_status != STATUS_NO_MORE_ENTRIES {
        return Ok(None);
    }
    Ok(Some(first))
}

fn open_sole_initial_thread_toolhelp(child: &Child) -> io::Result<OwnedHandle> {
    // Fallback when `NtGetNextThread` is unavailable.
    // SAFETY: the syscall takes plain values and returns an owned handle on success.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == ptr::without_provenance_mut(usize::MAX) {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the snapshot handle is valid and uniquely owned.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let size = size_of::<ThreadEntry>() as u32;
    let mut entry = ThreadEntry {
        size,
        ..ThreadEntry::default()
    };
    let child_id = child.id();
    let owner_end = offset_of!(ThreadEntry, owner_process_id) + size_of::<u32>();
    let mut thread_id = None;
    // SAFETY: the snapshot is live and entry is a correctly sized output buffer.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        if entry.size as usize >= owner_end
            && entry.owner_process_id == child_id
            && thread_id.replace(entry.thread_id).is_some()
        {
            return Err(io::Error::other("suspended child has multiple threads"));
        }
        entry.size = size;
        // SAFETY: the same live snapshot and sized buffer remain valid.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() != Some(ERROR_NO_MORE_FILES) {
        return Err(err);
    }
    let thread_id =
        thread_id.ok_or_else(|| io::Error::other("suspended child has no initial thread"))?;
    // SAFETY: plain value arguments. A null return signals failure.
    let thread = unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            thread_id,
        )
    };
    if thread.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenThread returned a valid, uniquely owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(thread) })
}

pub(super) fn resume_primary_thread(child: &Child) -> io::Result<()> {
    // Older stable Rust releases do not expose the primary thread handle on Child.
    // A process created suspended has only its initial thread before user code runs.
    let thread = match open_sole_initial_thread_nt(child)? {
        Some(thread) => thread,
        None => open_sole_initial_thread_toolhelp(child)?,
    };
    // SAFETY: the thread handle remains live and has query access.
    if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != child.id() {
        return Err(io::Error::other(
            "initial thread does not belong to the child",
        ));
    }
    // SAFETY: the verified thread handle is live and has suspend/resume access.
    match unsafe { ResumeThread(thread.as_raw_handle()) } {
        1 => Ok(()),
        u32::MAX => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other("unexpected initial thread suspend count")),
    }
}

impl Job {
    /// Puts `child` in a new kill-on-close job. `None` means the caller keeps the
    /// plain `Child::kill()` path (for example a parent job that forbids nesting).
    pub(super) fn for_child(child: &Child) -> Option<Self> {
        let job = Self::new().ok()?;
        job.assign(child).ok()?;
        Some(job)
    }

    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: null attributes and a null name ask for an unnamed job with the
        // default security descriptor; no pointer is read.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW returned a valid, uniquely owned handle.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
        job.set_limits(ExtendedLimitInformation::default(), 0)?;
        Ok(job)
    }

    /// Caps committed memory, for each process and for the job, and the number of live
    /// processes. Call it before [`Self::assign`].
    pub(super) fn limit(&self, memory_bytes: usize, max_processes: u32) -> io::Result<()> {
        let mut limits = ExtendedLimitInformation {
            process_memory_limit: memory_bytes,
            job_memory_limit: memory_bytes,
            ..ExtendedLimitInformation::default()
        };
        limits.basic_limit_information.active_process_limit = max_processes;
        let flags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_JOB_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        self.set_limits(limits, flags)
    }

    /// Replaces the job's limits. Kill-on-close always stays on.
    fn set_limits(&self, mut limits: ExtendedLimitInformation, flags: u32) -> io::Result<()> {
        limits.basic_limit_information.limit_flags = flags | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let len = size_of::<ExtendedLimitInformation>() as u32;
        // SAFETY: `self` owns a live job handle; `limits` is a properly laid out
        // `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` that outlives the call, and `len`
        // is its exact size. The call only reads from the buffer.
        let ok = unsafe {
            SetInformationJobObject(
                self.raw(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                ptr::from_ref(&limits).cast(),
                len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn assign(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles are live for the call: `self` owns the job handle and
        // `child` owns its process handle, which std opened with full access.
        if unsafe { AssignProcessToJobObject(self.raw(), child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Kills every process in the job and keeps the job handle open.
    pub(super) fn terminate(&self) -> io::Result<()> {
        // SAFETY: `self` owns the live job handle; the exit code is a plain value.
        if unsafe { TerminateJobObject(self.raw(), KILLED_EXIT_CODE) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Opens every process now in the job. Call this before [`Self::terminate`]: that
    /// empties the job's own process list and active count at once, while the processes
    /// are still exiting.
    pub(super) fn members(&self) -> io::Result<Members> {
        let mut list = ProcessIdList {
            assigned_processes: 0,
            listed_processes: 0,
            process_ids: [0; MAX_TRACKED_PROCESSES],
        };
        self.query(JOB_OBJECT_BASIC_PROCESS_ID_LIST, &mut list)?;
        let listed = listed_process_ids(&list)?;
        let mut members = Vec::with_capacity(listed.len());
        for &pid in listed {
            let pid = u32::try_from(pid).map_err(io::Error::other)?;
            if let Some(process) = self.open_member(pid)? {
                members.push(process);
            }
        }
        Ok(Members(members))
    }

    /// Opens `pid` for waiting. `None` means the process left the job by exiting, even
    /// if its PID now belongs to another process.
    fn open_member(&self, pid: u32) -> io::Result<Option<OwnedHandle>> {
        // SAFETY: plain value arguments. A null return signals failure.
        let process =
            unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
                Ok(None)
            } else {
                Err(err)
            };
        }
        // SAFETY: OpenProcess returned a valid, uniquely owned handle.
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        let mut in_job = 0;
        // SAFETY: both handles are live and `in_job` is a writable `BOOL`.
        if unsafe { IsProcessInJob(process.as_raw_handle(), self.raw(), &mut in_job) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((in_job != 0).then_some(process))
    }

    /// Number of processes that were ever in the job, including exited ones.
    pub(super) fn total_processes(&self) -> io::Result<u32> {
        let mut info = BasicAccountingInformation::default();
        self.query(JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION, &mut info)?;
        Ok(info.total_processes)
    }

    /// `T` must be the `repr(C)` structure that `class` documents.
    fn query<T>(&self, class: i32, info: &mut T) -> io::Result<()> {
        // SAFETY: `self` owns the live job handle; `info` is a writable buffer of exactly
        // the given length, and every caller's `T` holds only integers. The
        // returned-length pointer may be null.
        let ok = unsafe {
            QueryInformationJobObject(
                self.raw(),
                class,
                ptr::from_mut(info).cast(),
                size_of::<T>() as u32,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn raw(&self) -> Handle {
        self.0.as_raw_handle()
    }
}

fn listed_process_ids(list: &ProcessIdList) -> io::Result<&[usize]> {
    if list.listed_processes != list.assigned_processes {
        return Err(io::Error::other("job process list truncated"));
    }
    let count = usize::try_from(list.listed_processes).map_err(io::Error::other)?;
    list.process_ids
        .get(..count)
        .ok_or_else(|| io::Error::other("job process count exceeds buffer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_process_ids_rejects_truncation_and_oversized_counts() {
        let mut list = ProcessIdList {
            assigned_processes: 2,
            listed_processes: 2,
            process_ids: [0; MAX_TRACKED_PROCESSES],
        };
        list.process_ids[0] = 10;
        list.process_ids[1] = 20;
        assert_eq!(listed_process_ids(&list).unwrap(), &[10, 20]);

        list.assigned_processes = 3;
        assert!(listed_process_ids(&list).is_err());

        let oversized = u32::try_from(MAX_TRACKED_PROCESSES + 1).unwrap();
        list.assigned_processes = oversized;
        list.listed_processes = oversized;
        assert!(listed_process_ids(&list).is_err());
    }

    #[test]
    fn nt_get_next_thread_resumes_suspended_child_without_toolhelp_snapshot() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/c", "exit", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        let mut child = cmd.spawn().expect("spawn suspended cmd.exe");
        let thread = open_sole_initial_thread_nt(&child)
            .expect("NtGetNextThread should inspect suspended child")
            .expect("NtGetNextThread should return the sole initial thread on Windows");
        // SAFETY: `thread` is a valid owned handle with `THREAD_QUERY_LIMITED_INFORMATION`.
        let owner = unsafe { GetProcessIdOfThread(thread.as_raw_handle()) };
        assert_eq!(owner, child.id());
        // SAFETY: `thread` is a valid owned handle with `THREAD_SUSPEND_RESUME`.
        assert_eq!(unsafe { ResumeThread(thread.as_raw_handle()) }, 1);
        let status = child.wait().expect("wait resumed child");
        assert!(status.success());
    }
}
