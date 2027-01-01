//! Windows system tools and processor architecture, read from the OS itself.
//!
//! `%SystemRoot%`, `%PATH%` and the current directory belong to whoever started the
//! process, so none of them may choose which `cmd.exe` or `schtasks.exe` runs.
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};

/// Processor architecture of this process or of the machine under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arch {
    Amd64,
    Arm64,
    X86,
    /// A build target outside the three Windows architectures.
    Other,
}

impl Arch {
    /// Short name for people and diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Amd64 => "amd64",
            Self::Arm64 => "arm64",
            Self::X86 => "x86",
            Self::Other => std::env::consts::ARCH,
        }
    }

    /// Rust target name, the form update payloads are published under.
    pub fn target_name(self) -> &'static str {
        match self {
            Self::Amd64 => "x86_64",
            Self::Arm64 => "aarch64",
            Self::X86 => "x86",
            Self::Other => std::env::consts::ARCH,
        }
    }

    /// Map an `IMAGE_FILE_MACHINE_*` value. Anything unlisted is unknown.
    pub fn from_machine(machine: u16) -> Option<Self> {
        match machine {
            0x8664 => Some(Self::Amd64),
            0xAA64 => Some(Self::Arm64),
            0x014C => Some(Self::X86),
            _ => None,
        }
    }
}

/// Architecture this binary was built for. Updates must match it, not the machine:
/// an emulated amd64 daemon on an ARM PC still needs the amd64 payload.
pub fn process_arch() -> Arch {
    if cfg!(target_arch = "x86_64") {
        Arch::Amd64
    } else if cfg!(target_arch = "aarch64") {
        Arch::Arm64
    } else if cfg!(target_arch = "x86") {
        Arch::X86
    } else {
        Arch::Other
    }
}

/// Architecture of the machine, or `None` when the OS does not report it.
pub fn native_arch() -> Option<Arch> {
    #[cfg(windows)]
    {
        native::machine().and_then(Arch::from_machine)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Both architectures for diagnostics; `native` is null when unknown.
pub fn architecture() -> serde_json::Value {
    serde_json::json!({
        "process": process_arch().as_str(),
        "native": native_arch().map(Arch::as_str),
    })
}

fn validate_tool_name(name: &str) -> io::Result<()> {
    let stem = name
        .len()
        .checked_sub(4)
        .and_then(|at| Some((name.get(..at)?, name.get(at..)?)))
        .filter(|(_, extension)| extension.eq_ignore_ascii_case(".exe"))
        .map(|(stem, _)| stem);
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if stem.is_some_and(|s| !s.is_empty() && s.chars().all(plain) && !name.contains("..")) {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected a bare .exe system tool name",
    ))
}

/// Absolute path of `name` in the Windows system directory.
/// Fails off Windows, and for anything but a bare `.exe` file name.
pub fn system_tool(name: &str) -> io::Result<PathBuf> {
    validate_tool_name(name)?;
    #[cfg(windows)]
    {
        Ok(native::system_directory()?.join(name))
    }
    #[cfg(not(windows))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows system tools are unavailable on this platform",
        ))
    }
}

/// Program to run for `curl`: the Windows system copy, or `curl` by name elsewhere.
/// An unresolved system directory yields an empty program, which cannot spawn.
pub fn curl_program() -> PathBuf {
    if cfg!(windows) {
        system_tool("curl.exe").unwrap_or_default()
    } else {
        PathBuf::from("curl")
    }
}

#[cfg(windows)]
pub use dir_watch::DirChangeWatch;
#[cfg(windows)]
pub use process_stats::{ProcessHandle, ProcessTimesAndMemory};
#[cfg(windows)]
pub use socket_wake::SocketWake;

#[cfg(windows)]
#[allow(unsafe_code, reason = "audited FFI module: Win32 directory change notifications")]
mod dir_watch {
    use std::{
        fmt, io,
        os::windows::ffi::OsStrExt,
        path::Path,
    };
    use windows_sys::Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Storage::FileSystem::{
            FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION,
            FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
            FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification,
            FindFirstChangeNotificationW, FindNextChangeNotification,
        },
        System::Threading::WaitForSingleObject,
    };

    const SUBTREE_FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_CREATION;
    const NAME_OR_ATTR_FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_CREATION;
    const MAX_DRAIN_NOTIFICATIONS: usize = 64;

    /// Non-blocking Windows subtree change watcher backed by `FindFirstChangeNotificationW`.
    pub struct DirChangeWatch {
        handle: HANDLE,
    }

    // SAFETY: Windows change-notification handles are kernel objects without thread
    // affinity, and `DirChangeWatch` holds sole ownership until `Drop`.
    unsafe impl Send for DirChangeWatch {}

    impl fmt::Debug for DirChangeWatch {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("DirChangeWatch").finish_non_exhaustive()
        }
    }

    impl DirChangeWatch {
        fn open(path: &Path, subtree: bool, filter: u32) -> io::Result<Self> {
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            if wide.is_empty() || wide.contains(&0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid watch directory path",
                ));
            }
            wide.push(0);
            // SAFETY: `wide` is NUL-terminated UTF-16 and lives across the synchronous Win32 call.
            let handle =
                unsafe { FindFirstChangeNotificationW(wide.as_ptr(), i32::from(subtree), filter) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle })
        }

        /// Arm a subtree watch on `path`. Call before walking so changes during
        /// the initial scan signal the handle for the subsequent poll.
        pub fn new_subtree(path: &Path) -> io::Result<Self> {
            Self::open(path, true, SUBTREE_FILTER)
        }

        /// Arm a non-recursive watch on `path` covering creates, deletes, renames,
        /// attribute changes, and writes to direct children.
        pub fn new_shallow(path: &Path) -> io::Result<Self> {
            Self::open(path, false, SUBTREE_FILTER)
        }

        /// Arm a non-recursive watch on `path` covering name, creation, and attribute
        /// changes while ignoring in-place data writes to already-existing files (e.g. SQLite WAL).
        pub fn new_shallow_name_or_attr(path: &Path) -> io::Result<Self> {
            Self::open(path, false, NAME_OR_ATTR_FILTER)
        }

        /// Returns `Ok(false)` when no change has been signaled, `Ok(true)` after
        /// draining and re-arming one or more signaled notifications, or `Err` if
        /// the watch handle failed or overflowed (caller must drop and rescan).
        pub fn poll_changed(&mut self) -> io::Result<bool> {
            let mut changed = false;
            for _ in 0..MAX_DRAIN_NOTIFICATIONS {
                // SAFETY: `self.handle` is a valid change-notification handle owned by `self`.
                match unsafe { WaitForSingleObject(self.handle, 0) } {
                    WAIT_TIMEOUT => return Ok(changed),
                    WAIT_OBJECT_0 => {
                        changed = true;
                        // SAFETY: `self.handle` is a valid change-notification handle owned by `self`.
                        if unsafe { FindNextChangeNotification(self.handle) } == 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    _ => return Err(io::Error::last_os_error()),
                }
            }
            Err(io::Error::other("directory change notification backlog"))
        }
    }

    impl Drop for DirChangeWatch {
        fn drop(&mut self) {
            // SAFETY: `self.handle` was created by `FindFirstChangeNotificationW` and is closed once.
            unsafe {
                FindCloseChangeNotification(self.handle);
            }
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "audited FFI module: Win32 process handles, times and memory")]
mod process_stats {
    use std::{
        io,
        mem::size_of,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::{FILETIME, HANDLE},
        System::Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    };

    const FILETIME_TICKS_PER_S: u64 = 10_000_000;
    const FILETIME_UNIX_EPOCH_S: u64 = 11_644_473_600;
    const MS_PER_SECOND: u64 = 1_000;
    const STILL_ACTIVE: u32 = 259;

    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    // The pinned windows-sys features omit Win32_System_ProcessStatus; kernel32 exports K32GetProcessMemoryInfo.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(
            process: HANDLE,
            ppsmemcounters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    /// Direct per-process CPU time and resident memory reading without a process snapshot walk.
    #[derive(Clone, Copy, Debug)]
    pub struct ProcessTimesAndMemory {
        /// Unix epoch milliseconds at 1-second resolution (matching sysinfo).
        pub start_time_ms: u64,
        /// Cumulative kernel + user CPU time in 100-nanosecond ticks.
        pub cpu_ticks_100ns: u64,
        /// Resident working set size in bytes.
        pub resident_bytes: u64,
        /// True while the process has no exit time and its exit code is `STILL_ACTIVE`.
        pub alive: bool,
    }

    /// Pinned limited-query handle to one Windows process.
    pub struct ProcessHandle(OwnedHandle);

    impl ProcessHandle {
        pub fn open(pid: u32) -> io::Result<Self> {
            // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` returns a new
            // non-inheritable handle owned by the caller, or null on failure.
            let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `OpenProcess` succeeded and transferred sole ownership of `raw`.
            Ok(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
        }

        pub fn query(&self) -> io::Result<ProcessTimesAndMemory> {
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            // SAFETY: `self.0` owns a live handle with `PROCESS_QUERY_LIMITED_INFORMATION`,
            // and all four `FILETIME` pointers point to initialized stack storage.
            let ok = unsafe {
                GetProcessTimes(
                    self.0.as_raw_handle(),
                    &mut created,
                    &mut exited,
                    &mut kernel,
                    &mut user,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let to_ticks = |ft: FILETIME| {
                (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
            };
            let start_time_s = (to_ticks(created) / FILETIME_TICKS_PER_S)
                .checked_sub(FILETIME_UNIX_EPOCH_S)
                .filter(|&s| s > 0)
                .ok_or_else(|| io::Error::other("invalid process creation time"))?;
            let start_time_ms = start_time_s
                .checked_mul(MS_PER_SECOND)
                .ok_or_else(|| io::Error::other("process start time overflow"))?;
            let cpu_ticks_100ns = to_ticks(kernel).saturating_add(to_ticks(user));

            let mut exit_code: u32 = 0;
            // SAFETY: `self.0` owns a live handle with `PROCESS_QUERY_LIMITED_INFORMATION`,
            // and `&mut exit_code` points to writable stack storage.
            let exit_ok = unsafe { GetExitCodeProcess(self.0.as_raw_handle(), &mut exit_code) };
            if exit_ok == 0 {
                return Err(io::Error::last_os_error());
            }

            let mut counters = ProcessMemoryCounters {
                cb: size_of::<ProcessMemoryCounters>() as u32,
                page_fault_count: 0,
                peak_working_set_size: 0,
                working_set_size: 0,
                quota_peak_paged_pool_usage: 0,
                quota_paged_pool_usage: 0,
                quota_peak_non_paged_pool_usage: 0,
                quota_non_paged_pool_usage: 0,
                pagefile_usage: 0,
                peak_pagefile_usage: 0,
            };
            // SAFETY: `self.0` owns a live handle with `PROCESS_QUERY_LIMITED_INFORMATION`,
            // `ProcessMemoryCounters` matches the Win32 `PROCESS_MEMORY_COUNTERS` ABI layout,
            // and `counters.cb` equals its exact byte size.
            let mem_ok = unsafe {
                K32GetProcessMemoryInfo(self.0.as_raw_handle(), &mut counters, counters.cb)
            };
            if mem_ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(ProcessTimesAndMemory {
                start_time_ms,
                cpu_ticks_100ns,
                resident_bytes: counters.working_set_size as u64,
                // A process can also exit with code 259, but only an exited one has an exit time.
                alive: to_ticks(exited) == 0 && exit_code == STILL_ACTIVE,
            })
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "audited FFI module: Winsock events and Win32 waits")]
mod socket_wake {
    use std::{
        io, net::TcpStream,
        os::windows::io::{AsRawHandle, AsRawSocket, FromRawHandle, OwnedHandle},
        ptr::{null, null_mut},
        time::Duration,
    };
    use windows_sys::Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects},
    };

    // The pinned windows-sys build includes threading but not the Winsock module.
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAEventSelect(socket: usize, event: HANDLE, events: i32) -> i32;
    }
    const FD_READ: i32 = 1;
    const FD_CLOSE: i32 = 32;

    fn event() -> io::Result<OwnedHandle> {
        // SAFETY: unnamed manual-reset event, no inherited handles.
        let handle = unsafe { CreateEventW(null(), 1, 0, null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful CreateEventW transferred sole ownership.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    struct Registration<'a> {
        socket: &'a TcpStream,
        ready: OwnedHandle,
        attached: bool,
    }

    impl Registration<'_> {
        fn detach(&mut self) -> bool {
            if !self.attached {
                return true;
            }
            let raw = self.socket.as_raw_socket() as usize;
            // SAFETY: socket and event outlive the association. With a zero
            // event mask Winsock ignores the event handle.
            self.attached = unsafe { WSAEventSelect(raw, null_mut(), 0) } != 0;
            !self.attached && self.socket.set_nonblocking(false).is_ok()
        }
    }

    impl Drop for Registration<'_> {
        fn drop(&mut self) {
            self.detach();
        }
    }

    /// One-shot shutdown signal shared by the idle sockets of one dispatcher.
    /// A shutdown on a duplicate Winsock handle cannot cancel a pending recv.
    pub struct SocketWake(OwnedHandle);

    impl SocketWake {
        pub fn new() -> io::Result<Self> {
            event().map(Self)
        }

        pub fn signal(&self) {
            // SAFETY: the event is owned until the last waiter exits.
            unsafe { SetEvent(self.0.as_raw_handle()) };
        }

        /// Temporarily take over readiness on a blocking socket with no other
        /// I/O in flight. On false the caller must retire the connection.
        pub fn readable(&self, socket: &TcpStream, timeout: Duration) -> bool {
            self.wait_readable(socket, timeout).unwrap_or(false)
        }

        /// Return false for a wake signal or timeout, and propagate registration failures.
        pub fn wait_readable(&self, socket: &TcpStream, timeout: Duration) -> io::Result<bool> {
            let ready = event()?;
            let handles = [self.0.as_raw_handle(), ready.as_raw_handle()];
            let mut registration = Registration { socket, ready, attached: false };
            let raw = socket.as_raw_socket() as usize;
            // SAFETY: both handles remain valid until the registration drops.
            if unsafe { WSAEventSelect(raw, registration.ready.as_raw_handle(), FD_READ | FD_CLOSE) } != 0 {
                return Err(io::Error::last_os_error());
            }
            registration.attached = true;
            let ms = timeout.as_nanos().div_ceil(1_000_000).min(u128::from(u32::MAX - 1)) as u32;
            // SAFETY: the array holds exactly two live handles. The stop event
            // comes first, so it wins even when a client sends during shutdown.
            let code = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
            if !registration.detach() {
                return Err(io::Error::other("socket event detach failed"));
            }
            match code {
                WAIT_OBJECT_0 | WAIT_TIMEOUT => Ok(false),
                n if n == WAIT_OBJECT_0 + 1 => Ok(true),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "audited FFI module: system directory and processor architecture from Win32")]
mod native {
    use std::{ffi::OsString, io, os::windows::ffi::OsStringExt, path::PathBuf, sync::OnceLock};
    use windows_sys::Win32::{
        Foundation::HANDLE,
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            SystemInformation::GetSystemDirectoryW,
            Threading::GetCurrentProcess,
        },
    };

    fn read_system_directory() -> io::Result<PathBuf> {
        let mut buffer = vec![0u16; 260];
        loop {
            let capacity = u32::try_from(buffer.len()).map_err(io::Error::other)?;
            // SAFETY: `buffer` is writable for exactly `capacity` UTF-16 units.
            let written = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), capacity) } as usize;
            if written == 0 {
                return Err(io::Error::last_os_error());
            }
            if written < buffer.len() {
                let path = PathBuf::from(OsString::from_wide(&buffer[..written]));
                return if path.is_absolute() {
                    Ok(path)
                } else {
                    Err(io::Error::other("Windows system directory is not absolute"))
                };
            }
            // Too small: `written` is the size needed, including the terminator.
            buffer.resize(written + 1, 0);
        }
    }

    pub(super) fn system_directory() -> io::Result<PathBuf> {
        static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
        if let Some(path) = DIRECTORY.get() {
            return Ok(path.clone());
        }
        let path = read_system_directory()?;
        Ok(DIRECTORY.get_or_init(|| path).clone())
    }

    type IsWow64Process2 = unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> i32;

    /// Looked up at run time: a static import would stop the program from
    /// starting on Windows builds that predate the function.
    pub(super) fn machine() -> Option<u16> {
        let kernel32: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        // SAFETY: the name is NUL-terminated, and kernel32 stays loaded for the
        // life of every Windows process, so the borrowed handle cannot dangle.
        let module = unsafe { GetModuleHandleW(kernel32.as_ptr()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a live module handle and the name is NUL-terminated.
        let address = unsafe { GetProcAddress(module, c"IsWow64Process2".as_ptr().cast()) }?;
        // SAFETY: the documented signature of `IsWow64Process2` is
        // `BOOL (HANDLE, USHORT*, USHORT*)`, which `IsWow64Process2` above matches.
        let query = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, IsWow64Process2>(address)
        };
        let (mut process, mut native) = (0u16, 0u16);
        // SAFETY: the pseudo handle is always valid and both outputs are live `u16`s.
        let ok = unsafe { query(GetCurrentProcess(), &mut process, &mut native) };
        (ok != 0).then_some(native)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_must_be_bare_executables() {
        for bad in [
            "", ".exe", "cmd", "cmd.com", "cmd.exe.", "..", "..exe", "..\\cmd.exe", "../cmd.exe",
            "a/cmd.exe", "a\\cmd.exe", "C:cmd.exe", "cmd.exe:x.exe", "a..b.exe", "cmd .exe",
            "cmd\0.exe", "é.exe",
        ] {
            let error = system_tool(bad).expect_err(bad);
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn machine_values_map_and_everything_else_is_unknown() {
        assert_eq!(Arch::from_machine(0x8664), Some(Arch::Amd64));
        assert_eq!(Arch::from_machine(0xAA64), Some(Arch::Arm64));
        assert_eq!(Arch::from_machine(0x014C), Some(Arch::X86));
        for unknown in [0, 0x01C4, 0x5064, 0xFFFF] {
            assert_eq!(Arch::from_machine(unknown), None);
        }
    }

    #[test]
    fn process_architecture_keeps_the_published_target_name() {
        assert_eq!(process_arch().target_name(), std::env::consts::ARCH);
    }

    #[cfg(windows)]
    #[test]
    fn tools_resolve_inside_the_real_system_directory() {
        for name in ["cmd.exe", "schtasks.exe", "whoami.exe", "taskkill.exe", "tasklist.exe"] {
            let path = system_tool(name).unwrap();
            assert!(path.is_absolute() && path.is_file(), "{path:?}");
        }
        assert!(native_arch().is_some());
    }

    /// The environment is process-wide, so the hostile values live in a child.
    #[cfg(windows)]
    #[test]
    fn hostile_environment_does_not_move_system_tools() {
        if std::env::var_os("FW_TEST_SYSTEM_TOOL_CHILD").is_some() {
            println!("resolved={}", system_tool("cmd.exe").unwrap().display());
            return;
        }
        let expected = system_tool("cmd.exe").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("windows_host::tests::hostile_environment_does_not_move_system_tools")
            .env("FW_TEST_SYSTEM_TOOL_CHILD", "1")
            .env("SystemRoot", "C:/attacker")
            .env("windir", "C:/attacker")
            .env("PATH", "C:/attacker")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains(&format!("resolved={}", expected.display())), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn dir_change_watch_signals_on_subtree_write_and_resets() {
        let dir = std::env::temp_dir().join(format!(
            "fw-dir-watch-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        let mut watch = DirChangeWatch::new_subtree(&dir).unwrap();
        assert!(!watch.poll_changed().unwrap());
        std::fs::write(sub.join("entry.jsonl"), b"hello\n").unwrap();
        assert!(watch.poll_changed().unwrap());
        assert!(!watch.poll_changed().unwrap());
        drop(watch);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn process_handle_queries_self_times_and_memory() {
        let handle = ProcessHandle::open(std::process::id()).unwrap();
        let first = handle.query().unwrap();
        assert!(first.alive);
        assert!(first.start_time_ms > 0);
        assert!(first.resident_bytes > 0);
        let second = handle.query().unwrap();
        assert_eq!(second.start_time_ms, first.start_time_ms);
        assert!(second.cpu_ticks_100ns >= first.cpu_ticks_100ns);
    }

    #[cfg(windows)]
    #[test]
    fn process_handle_reports_an_exit_code_of_still_active_as_dead() {
        let mut child = std::process::Command::new(system_tool("cmd.exe").unwrap())
            .args(["/d", "/c", "exit 259"])
            .spawn()
            .unwrap();
        let handle = ProcessHandle::open(child.id()).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(259));
        assert!(!handle.query().unwrap().alive);
    }

    #[cfg(not(windows))]
    #[test]
    fn system_tools_are_unsupported_elsewhere() {
        assert_eq!(system_tool("cmd.exe").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(curl_program(), PathBuf::from("curl"));
        assert_eq!(native_arch(), None);
    }
}
