//! Windows process containment using a kill-on-close Job Object.

use std::ffi::c_void;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;
use std::ptr;

type Handle = *mut c_void;

const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
const THREAD_SUSPEND_RESUME: u32 = 0x0002;
const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
const ERROR_NO_MORE_FILES: i32 = 18;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
/// `JOBOBJECTINFOCLASS::JobObjectExtendedLimitInformation`.
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;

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

// Sizes from the Windows SDK headers; a layout slip fails the build, not the probe.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<ExtendedLimitInformation>() == 144);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<ExtendedLimitInformation>() == 112);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
    fn Thread32First(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
    fn Thread32Next(snapshot: Handle, entry: *mut ThreadEntry) -> i32;
    fn OpenThread(access: u32, inherit: i32, thread_id: u32) -> Handle;
    fn GetProcessIdOfThread(thread: Handle) -> u32;
    fn ResumeThread(thread: Handle) -> u32;
}

/// Sole owner of an anonymous job handle. Closing it terminates all job members.
pub(super) struct Job(OwnedHandle);

pub(super) fn resume_primary_thread(child: &Child) -> io::Result<()> {
    // Older stable Rust releases do not expose the primary thread handle on Child.
    // A process created suspended has only its initial thread before user code runs.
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
    let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
    // SAFETY: the thread handle remains live and has query access.
    if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != child_id {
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
        let mut limits = ExtendedLimitInformation::default();
        limits.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let len = size_of::<ExtendedLimitInformation>() as u32;
        // SAFETY: `job` is a live job handle; `limits` is a properly laid out
        // `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` that outlives the call, and `len`
        // is its exact size. The call only reads from the buffer.
        let ok = unsafe {
            SetInformationJobObject(
                job.raw(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                ptr::from_ref(&limits).cast(),
                len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    pub(super) fn assign(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles are live for the call: `self` owns the job handle and
        // `child` owns its process handle, which std opened with full access.
        if unsafe { AssignProcessToJobObject(self.raw(), child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn raw(&self) -> Handle {
        self.0.as_raw_handle()
    }
}
