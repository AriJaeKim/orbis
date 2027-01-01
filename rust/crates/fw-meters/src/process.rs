//! Read-only CLI transports. Child output and health checks are bounded.
use std::io::{BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use fw_core::child_wait::{TimeoutPolicy, wait_child_until};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use crate::io::{MAX_QUOTA_RESPONSE_BYTES, read_line, read_quota_response};
use crate::meter::MeterError;

pub(crate) fn codex(
    executable: &Path,
    timeout: Duration,
    codex_home: Option<&Path>,
) -> Result<(Vec<u8>, Duration), MeterError> {
    let start = Instant::now();
    let deadline = deadline(start, timeout)?;
    let mut child = spawn(executable, &["app-server"], Stdio::piped(), fw_core::child_env::Child::Codex, codex_home)?;
    let mut input = child.child.stdin.take().ok_or(MeterError::Unavailable)?;
    let stdout = child.child.stdout.take().ok_or(MeterError::Unavailable)?;
    let (sender, receiver) = sync_channel(4);
    thread::Builder::new()
        .spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                let mut frame = Vec::new();
                let read = match read_line(&mut stdout, &mut frame, MAX_QUOTA_RESPONSE_BYTES) {
                    Ok(0) => break,
                    Ok(_) => Ok(frame),
                    Err(_) => Err(MeterError::InvalidData),
                };
                let failed = read.is_err();
                if sender.send(read).is_err() || failed {
                    break;
                }
            }
        })
        .map_err(|_| MeterError::Unavailable)?;

    request(
        &mut input,
        json!({
            "id": 0, "method": "initialize",
            "params": {"clientInfo": {"name": "fleet-watch", "title": "Fleet Watch", "version": "1"}}
        }),
    )?;
    reply(&receiver, deadline, 0)?;
    request(&mut input, json!({"method": "initialized", "params": {}}))?;
    request(
        &mut input,
        json!({"id": 1, "method": "account/read", "params": {"refreshToken": false}}),
    )?;
    let bytes = reply(&receiver, deadline, 1)?;
    let account: AccountReply =
        serde_json::from_slice(&bytes).map_err(|_| MeterError::InvalidData)?;
    if account.account.as_ref().map(|a| a.kind.as_str()) != Some("chatgpt") {
        return Err(MeterError::Unavailable);
    }
    request(
        &mut input,
        json!({"id": 2, "method": "account/rateLimits/read"}),
    )?;
    let bytes = reply(&receiver, deadline, 2)?;
    drop(input);
    Ok((bytes, start.elapsed()))
}

#[derive(Deserialize)]
struct AccountReply {
    account: Option<Account>,
}

#[derive(Deserialize)]
struct Account {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Reply<'a> {
    id: Option<Value>,
    method: Option<serde::de::IgnoredAny>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    error: Option<serde::de::IgnoredAny>,
}

fn reply(
    receiver: &Receiver<Result<Vec<u8>, MeterError>>,
    deadline: Instant,
    id: u64,
) -> Result<Vec<u8>, MeterError> {
    for _ in 0..128 {
        let bytes = receive(receiver, deadline)?;
        let frame: Reply<'_> =
            serde_json::from_slice(&bytes).map_err(|_| MeterError::InvalidData)?;
        if frame.id.as_ref().and_then(Value::as_u64) != Some(id) || frame.method.is_some() {
            continue;
        }
        if frame.error.is_some() {
            return Err(MeterError::Unavailable);
        }
        return frame
            .result
            .map(|raw| raw.get().as_bytes().to_vec())
            .ok_or(MeterError::InvalidData);
    }
    Err(MeterError::InvalidData)
}

fn request(input: &mut ChildStdin, value: Value) -> Result<(), MeterError> {
    let mut frame = value.to_string();
    frame.push('\n');
    input
        .write_all(frame.as_bytes())
        .map_err(|_| MeterError::Unavailable)
}

pub(crate) fn antigravity(
    executable: &Path,
    timeout: Duration,
    usage_subcommand: bool,
) -> Result<(Vec<u8>, Duration), MeterError> {
    let start = Instant::now();
    let deadline = deadline(start, timeout)?;
    let print_timeout = format!("{}s", timeout.as_secs().max(1));
    let args: &[&str] = if usage_subcommand {
        &["usage", "--output-format", "json"]
    } else {
        &[
            "-p",
            "/usage",
            "--print-timeout",
            &print_timeout,
            "--output-format",
            "json",
        ]
    };
    let mut child = spawn(executable, args, Stdio::null(), fw_core::child_env::Child::Agy, None)?;
    let stdout = child.child.stdout.take().ok_or(MeterError::Unavailable)?;
    let (sender, receiver) = sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let read = read_quota_response(stdout);
            let _ = sender.send(read);
        })
        .map_err(|_| MeterError::Unavailable)?;
    let bytes = receive(&receiver, deadline)?;
    let poll = Duration::from_millis(10);
    let status = wait_child_until(&mut child, deadline, poll, TimeoutPolicy::Detach)
        .map_err(|_| MeterError::Unavailable)?
        .ok_or(MeterError::Timeout)?;
    if !status.success() {
        return Err(MeterError::Unavailable);
    }
    Ok((bytes, start.elapsed()))
}

fn time_left(deadline: Instant) -> Result<Duration, MeterError> {
    deadline
        .checked_duration_since(Instant::now())
        .ok_or(MeterError::Timeout)
}

fn receive<T>(
    receiver: &Receiver<Result<T, MeterError>>,
    deadline: Instant,
) -> Result<T, MeterError> {
    receiver
        .recv_timeout(time_left(deadline)?)
        .map_err(|error| match error {
            RecvTimeoutError::Timeout => MeterError::Timeout,
            RecvTimeoutError::Disconnected => MeterError::Unavailable,
        })?
}

fn deadline(start: Instant, timeout: Duration) -> Result<Instant, MeterError> {
    if timeout.is_zero() {
        return Err(MeterError::InvalidClock);
    }
    start.checked_add(timeout).ok_or(MeterError::InvalidClock)
}

fn spawn(executable: &Path, args: &[&str], stdin: Stdio, child: fw_core::child_env::Child, codex_home: Option<&Path>) -> Result<ChildGuard, MeterError> {
    // Use explicit native binaries. A Windows batch wrapper would require a shell.
    if !executable.is_absolute()
        || (cfg!(windows)
            && !executable
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
    {
        return Err(MeterError::Unavailable);
    }
    let mut cmd = fw_core::child_env::command(executable, child);
    if let Some(home) = codex_home {
        cmd.env("CODEX_HOME", home);
    }
    cmd.args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    ChildGuard::spawn_in_tree(&mut cmd).map_err(|_| MeterError::Unavailable)
}

#[cfg(unix)]
mod group;
#[cfg(windows)]
mod job;
mod sandbox;
pub mod stop;

/// Owns a spawned child and reaps its process tree on explicit termination or drop.
///
/// On Windows the child is also placed in an anonymous Job Object configured with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. The guard holds the only handle to that job,
/// so closing it (via [`Self::terminate_tree`], on drop, or by the OS when this process
/// dies abruptly) terminates the whole child process tree, not just the direct child.
/// [`Self::new`] wraps an already-running child and falls back to `Child::kill()` if
/// assignment fails. [`Self::spawn_in_tree`] requires containment before execution.
///
/// On Unix, [`Self::spawn_in_tree`] gives the child its own process group, and
/// [`Self::terminate_tree`] / [`Drop`] sends `SIGKILL` to it before `Child::kill()`.
pub struct ChildGuard {
    child: Child,
    #[cfg(windows)]
    job: Option<job::Job>,
    #[cfg(unix)]
    kill_process_group: bool,
    bounded_kill_attempted: bool,
}

impl ChildGuard {
    pub fn new(child: Child) -> Self {
        Self {
            #[cfg(windows)]
            job: job::Job::for_child(&child),
            #[cfg(unix)]
            kill_process_group: false,
            bounded_kill_attempted: false,
            child,
        }
    }

    /// Spawns `cmd` isolated in a process tree (Windows Job Object or Unix process group)
    /// so [`Self::terminate_tree`] and [`Drop`] kill both the child and its descendants.
    /// On Windows this sets the creation flags for a suspended, console-free launch.
    pub fn spawn_in_tree(cmd: &mut Command) -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            Self::spawn_in_windows_job(cmd, job::Job::assign)
        }
        #[cfg(not(windows))]
        {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            Ok(Self {
                child: cmd.spawn()?,
                #[cfg(unix)]
                kill_process_group: true,
                bounded_kill_attempted: false,
            })
        }
    }

    /// Create a new session without a controlling terminal. The child also leads
    /// its own process group, so timeout cleanup works as in `spawn_in_tree`.
    #[cfg(unix)]
    #[allow(unsafe_code, reason = "`pre_exec` is unsafe: the child must lead its own session")]
    pub fn spawn_in_session(cmd: &mut Command) -> std::io::Result<Self> {
        use std::os::unix::process::CommandExt;

        // Do not set process_group(0) first: a group leader cannot call setsid.
        // SAFETY: Only async-signal-safe setsid and errno capture run after fork.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self {
            child: cmd.spawn()?,
            kill_process_group: true,
            bounded_kill_attempted: false,
        })
    }

    #[cfg(windows)]
    fn spawn_in_windows_job(
        cmd: &mut Command,
        assign: impl FnOnce(&job::Job, &Child) -> std::io::Result<()>,
    ) -> std::io::Result<Self> {
        use std::os::windows::process::CommandExt;

        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let job = job::Job::new()?;
        let mut guard = Self {
            child: cmd
                .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
                .spawn()?,
            job: None,
            bounded_kill_attempted: false,
        };
        // On either error the guard kills and reaps the child before returning.
        assign(&job, &guard.child)?;
        guard.job = Some(job);
        job::resume_primary_thread(&guard.child)?;
        Ok(guard)
    }

    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Polls whether the direct child has exited without prematurely releasing its
    /// Unix PID/PGID while process-group cleanup is still armed.
    ///
    /// On Unix, when process-group termination is armed, this inspects
    /// exit status via `waitid(..., WEXITED | WNOHANG | WNOWAIT)` so the zombie stays
    /// kernel-pinned until [`Self::terminate_tree`] / [`Self::kill_and_wait`] kills any
    /// surviving grandchildren and reaps the child. If `waitid` is unavailable or fails
    /// to decode the status, it falls back to `Child::try_wait()` and immediately disarms
    /// process-group killing on reap so `kill(-pgid, SIGKILL)` is never sent after reap.
    ///
    /// On Windows, the Job Object already handles process-tree teardown atomically,
    /// so this delegates directly to `Child::try_wait()`.
    #[allow(unsafe_code, reason = "`waitid` looks at the child without reaping it")]
    pub fn try_wait_exited(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        #[cfg(windows)]
        {
            self.child.try_wait()
        }
        #[cfg(unix)]
        {
            if !self.kill_process_group {
                return self.child.try_wait();
            }

            use std::os::unix::process::ExitStatusExt;

            #[allow(
                clippy::useless_conversion,
                reason = "`id_t` is `u32` on some Unix targets and another type on others"
            )]
            if let Ok(pid) = libc::id_t::try_from(self.child.id())
                && pid > 0
            {
                loop {
                    // SAFETY: `siginfo_t` is a C POD struct; POSIX `waitid` requires zeroing
                    // `si_pid` so `WNOHANG` can distinguish an unchanged child (`si_pid == 0`).
                    let mut siginfo: libc::siginfo_t = unsafe { std::mem::zeroed() };
                    // SAFETY: `pid` is the owned unreaped child PID; `siginfo` is a valid
                    // writable out-pointer; `WNOWAIT` inspects exit state without reaping.
                    let rc = unsafe {
                        libc::waitid(
                            libc::P_PID,
                            pid,
                            &mut siginfo,
                            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                        )
                    };
                    if rc == 0 {
                        // SAFETY: `waitid` succeeded; reading `si_pid` and `si_status` from
                        // the populated `siginfo_t` is valid per POSIX.
                        let si_pid = unsafe { siginfo.si_pid() };
                        if si_pid == 0 {
                            return Ok(None);
                        }
                        // SAFETY: as above, and `si_pid != 0` confirms `waitid` filled in a child
                        // state change, the case in which `si_status` is set.
                        let si_status = unsafe { siginfo.si_status() };
                        let raw = match siginfo.si_code {
                            libc::CLD_EXITED => Some((si_status & 0xff) << 8),
                            libc::CLD_KILLED if (si_status & 0x7f) != 0 => Some(si_status & 0x7f),
                            libc::CLD_DUMPED if (si_status & 0x7f) != 0 => {
                                Some((si_status & 0x7f) | 0x80)
                            }
                            _ => None,
                        };
                        if let Some(raw) = raw {
                            return Ok(Some(std::process::ExitStatus::from_raw(raw)));
                        }
                        break;
                    }
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    if err.raw_os_error() == Some(libc::ECHILD) {
                        self.kill_process_group = false;
                    }
                    break;
                }
            }

            // Fallback when `waitid(..., WNOWAIT)` is unavailable or returns an unexpected
            // `si_code`: reap via `Child::try_wait()` and immediately disarm `kill_process_group`
            // so `kill(-pgid, SIGKILL)` is never called on an already-reaped PID.
            let status = self.child.try_wait()?;
            if status.is_some() {
                self.kill_process_group = false;
            }
            Ok(status)
        }
        #[cfg(not(any(windows, unix)))]
        {
            self.child.try_wait()
        }
    }

    /// Terminates the entire child process tree without blocking on `wait()`.
    #[allow(unsafe_code, reason = "signals the child process group through libc")]
    pub fn terminate_tree(&mut self) {
        // Closing the job / killing the process group kills every process still in it,
        // including grandchildren that outlive a direct child which already exited.
        #[cfg(windows)]
        drop(self.job.take());
        #[cfg(unix)]
        if self.kill_process_group {
            self.kill_process_group = false;
            if let Ok(pgid) = i32::try_from(self.child.id())
                && pgid > 0
            {
                // SAFETY: `pgid > 0`, targeting the dedicated process group created by
                // `process_group(0)` or `setsid()` before exec.
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
        let _ = self.child.kill();
    }

    /// Terminates the entire child process tree and reaps the direct child.
    pub fn kill_and_wait(&mut self) {
        self.terminate_tree();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.wait();
        }
        #[cfg(unix)]
        {
            self.kill_process_group = false;
        }
    }
}

/// Polls without releasing the process group, and kills the whole tree.
impl fw_core::child_wait::PollChild for ChildGuard {
    fn poll_exit(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.try_wait_exited()
    }

    fn kill_and_reap(&mut self) {
        self.kill_and_wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.bounded_kill_attempted {
            self.terminate_tree();
            let _ = self.child.try_wait();
        } else {
            self.kill_and_wait();
        }
    }
}

#[cfg(test)]
mod child_env_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_spawn_requires_tree_containment() {
        let exe = std::env::current_exe().unwrap();
        let mut guard = spawn(&exe, &["--list"], Stdio::null(), fw_core::child_env::Child::Tool, None).unwrap();
        #[cfg(windows)]
        assert!(guard.job.is_some());
        #[cfg(unix)]
        assert!(guard.kill_process_group);
        guard.kill_and_wait();
        assert!(guard.try_wait_exited().unwrap().is_some());
    }

    #[test]
    fn codex_rpc_ignores_notifications_requests_and_other_replies() {
        let (sender, receiver) = sync_channel(4);
        for frame in [
            br#"{"method":"notice","params":{}}"#.as_slice(),
            br#"{"id":"server-request","method":"notice"}"#,
            br#"{"id":1,"result":{"other":true}}"#,
            br#"{"id":2,"result":{"window":300}}"#,
        ] {
            sender.send(Ok(frame.to_vec())).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(reply(&receiver, deadline, 2).unwrap(), br#"{"window":300}"#);
    }

    #[test]
    fn codex_rpc_error_and_deadline_fail_closed() {
        let (sender, receiver) = sync_channel(1);
        sender
            .send(Ok(
                br#"{"id":2,"error":{"message":"provider error details"}}"#.to_vec(),
            ))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(reply(&receiver, deadline, 2), Err(MeterError::Unavailable));
        let expired = Instant::now() - Duration::from_millis(1);
        assert_eq!(reply(&receiver, expired, 2), Err(MeterError::Timeout));
    }
}

#[allow(unsafe_code, reason = "tests inspect real processes and jobs through Win32")]
#[cfg(all(test, windows))]
mod windows_job_tests {
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::ChildGuard;
    use super::job::Job;
    use fw_core::child_wait::{TimeoutPolicy, wait_child_until};

    type Handle = *mut c_void;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    /// `JOBOBJECTINFOCLASS::JobObjectBasicProcessIdList`.
    const JOB_OBJECT_BASIC_PROCESS_ID_LIST: i32 = 3;
    const EXIT_WAIT_MS: u32 = 10_000;
    const TREE_WAIT: Duration = Duration::from_secs(10);
    const POLL: Duration = Duration::from_millis(20);
    /// Long enough to outlive every assertion; the tests kill it well before.
    const PING_COUNT: &str = "120";

    /// `JOBOBJECT_BASIC_PROCESS_ID_LIST` with room for a small tree.
    #[repr(C)]
    struct ProcessIdList {
        assigned: u32,
        listed: u32,
        ids: [usize; 16],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryInformationJobObject(
            job: Handle,
            class: i32,
            info: *mut c_void,
            len: u32,
            returned: *mut u32,
        ) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn GetProcessHandleCount(process: Handle, count: *mut u32) -> i32;
    }

    /// An owned process handle opened for waiting, so a reused PID can't fool us.
    struct Waitable(Handle);

    impl Waitable {
        /// `None` when the process is already gone.
        fn open(pid: u32) -> Option<Self> {
            // SAFETY: plain value arguments; a null return is checked below.
            let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
            (!handle.is_null()).then_some(Self(handle))
        }

        fn running(&self) -> bool {
            // SAFETY: `self.0` is a live process handle owned by this value.
            unsafe { WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT }
        }

        fn exited(&self) -> bool {
            // SAFETY: `self.0` is a live process handle owned by this value.
            unsafe { WaitForSingleObject(self.0, EXIT_WAIT_MS) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for Waitable {
        fn drop(&mut self) {
            // SAFETY: owned handle, closed exactly once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn system32(exe: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot").expect("SystemRoot");
        PathBuf::from(root).join("System32").join(exe)
    }

    fn spawn_quiet(exe: &str, args: &[&str]) -> Child {
        Command::new(system32(exe))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn system binary")
    }

    fn job_pids(job: &Job) -> Vec<u32> {
        let mut list = ProcessIdList {
            assigned: 0,
            listed: 0,
            ids: [0; 16],
        };
        let len = u32::try_from(std::mem::size_of::<ProcessIdList>()).unwrap();
        // SAFETY: `job` is live; `list` is a writable buffer of exactly `len` bytes.
        let ok = unsafe {
            QueryInformationJobObject(
                job.raw(),
                JOB_OBJECT_BASIC_PROCESS_ID_LIST,
                std::ptr::from_mut(&mut list).cast(),
                len,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok, 0, "query job process list");
        let listed = usize::try_from(list.listed).unwrap();
        list.ids[..listed]
            .iter()
            .map(|&id| u32::try_from(id).unwrap())
            .collect()
    }

    fn handle_count() -> u32 {
        let mut count = 0;
        // SAFETY: the pseudo handle needs no close; `count` is a valid out pointer.
        let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        assert_ne!(ok, 0);
        count
    }

    #[test]
    fn guard_drop_kills_child_and_grandchild() {
        // cmd.exe starts ping.exe, giving a two-process tree inside the job.
        let child = spawn_quiet(
            "cmd.exe",
            &["/d", "/c", "ping", "-n", PING_COUNT, "127.0.0.1"],
        );
        let guard = ChildGuard::new(child);
        let job = guard.job.as_ref().expect("job assigned");
        let deadline = Instant::now() + TREE_WAIT;
        // Short-lived helpers can pass through the job; wait for two live members
        // (cmd.exe and the long-running ping.exe).
        let tree = loop {
            let live: Vec<Waitable> = job_pids(job)
                .into_iter()
                .filter_map(Waitable::open)
                .filter(Waitable::running)
                .collect();
            if live.len() >= 2 {
                break live;
            }
            assert!(Instant::now() < deadline, "grandchild never joined the job");
            thread::sleep(POLL);
        };
        drop(guard);
        assert!(
            tree.iter().all(Waitable::exited),
            "process tree survived drop"
        );
    }

    #[test]
    fn closing_job_alone_kills_child() {
        // Models an abrupt parent exit: no `Child::kill()`, only the job handle closes.
        let mut child = spawn_quiet("ping.exe", &["-n", PING_COUNT, "127.0.0.1"]);
        let job = Job::for_child(&child).expect("job assigned");
        drop(job);
        let deadline = Instant::now() + TREE_WAIT;
        let exit = wait_child_until(&mut child, deadline, POLL, TimeoutPolicy::Detach);
        assert!(exit.expect("try_wait").is_some(), "child survived job close");
    }

    #[test]
    fn guard_without_job_still_kills_child() {
        // The fallback for a child already running when it is wrapped.
        let child = spawn_quiet("ping.exe", &["-n", PING_COUNT, "127.0.0.1"]);
        let waitable = Waitable::open(child.id()).expect("open child");
        drop(ChildGuard {
            child,
            job: None,
            bounded_kill_attempted: false,
        });
        assert!(waitable.exited(), "child survived fallback kill");
    }

    #[test]
    fn job_create_and_close_leaks_no_handles() {
        const ROUNDS: u32 = 256;
        // Other tests run in parallel and open short-lived handles; a leak here would
        // add one per round, far above this slack.
        const SLACK: u32 = 32;
        let before = handle_count();
        for _ in 0..ROUNDS {
            drop(Job::new().expect("create job"));
        }
        let after = handle_count();
        assert!(after < before + SLACK, "handles {before} -> {after}");
    }

    #[test]
    fn failed_job_assignment_kills_the_child_before_it_can_execute() {
        let mut cmd = Command::new(system32("cmd.exe"));
        cmd.args(["/d", "/c", "exit", "73"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut waitable = None;
        let result = ChildGuard::spawn_in_windows_job(&mut cmd, |_, child| {
            let handle = Waitable::open(child.id()).expect("open suspended child");
            // SAFETY: `handle` owns a live process handle. An unsuspended cmd.exe
            // would be free to exit during this deliberately delayed assignment.
            assert_eq!(unsafe { WaitForSingleObject(handle.0, 500) }, WAIT_TIMEOUT);
            waitable = Some(handle);
            Err(std::io::Error::from_raw_os_error(5)) // ERROR_ACCESS_DENIED
        });
        assert_eq!(
            result.err().expect("assignment must fail").raw_os_error(),
            Some(5)
        );
        assert!(
            waitable.unwrap().exited(),
            "suspended child survived failure"
        );
    }

    #[test]
    fn terminate_tree_and_kill_and_wait_are_idempotent_after_taking_job() {
        let mut cmd = Command::new(system32("ping.exe"));
        cmd.args(["-n", PING_COUNT, "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut guard = ChildGuard::spawn_in_tree(&mut cmd).expect("spawn_in_tree");
        let waitable = Waitable::open(guard.child_mut().id()).expect("open child");
        assert!(guard.job.is_some());

        guard.terminate_tree();
        assert!(guard.job.is_none());
        // Calling terminate_tree and kill_and_wait again must be safe and idempotent.
        guard.terminate_tree();
        guard.kill_and_wait();
        guard.kill_and_wait();
        drop(guard);
        assert!(waitable.exited(), "child survived terminate_tree");
    }

    #[test]
    fn try_wait_exited_observes_normal_exit_cleanly() {
        let mut cmd = Command::new(system32("cmd.exe"));
        cmd.args(["/d", "/c", "exit", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut guard = ChildGuard::spawn_in_tree(&mut cmd).expect("spawn_in_tree");
        let deadline = Instant::now() + TREE_WAIT;
        let status = wait_child_until(&mut guard, deadline, POLL, TimeoutPolicy::Detach)
            .expect("try_wait_exited")
            .expect("child did not exit");
        assert!(status.success());
        guard.kill_and_wait();
    }
}

#[allow(unsafe_code, reason = "tests inspect real sessions and process groups through libc")]
#[cfg(all(test, unix))]
mod unix_pgid_tests {
    use std::process::{Command, Stdio};

    use super::ChildGuard;

    #[test]
    fn session_child_leads_its_own_session_and_process_group() {
        let mut guard = ChildGuard::spawn_in_session(Command::new("/bin/sleep").arg("30")).unwrap();
        let pid = libc::pid_t::try_from(guard.child_mut().id()).unwrap();
        // SAFETY: Both calls only query the live child by its process ID.
        unsafe {
            assert_eq!(libc::getsid(pid), pid);
            assert_eq!(libc::getpgid(pid), pid);
        }
        assert!(guard.kill_process_group);
        guard.kill_and_wait();
        assert!(!guard.child_mut().wait().unwrap().success());
    }

    #[test]
    fn terminate_tree_disarms_pgid_kill_before_reap_and_drop() {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut guard = ChildGuard::spawn_in_tree(&mut cmd).expect("spawn_in_tree");
        assert!(guard.kill_process_group);

        guard.terminate_tree();
        assert!(!guard.kill_process_group);

        guard.kill_and_wait();
        assert!(!guard.kill_process_group);
    }

    #[test]
    fn try_wait_exited_preserves_pgid_until_kill_and_wait_reaps() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut guard = ChildGuard::spawn_in_tree(&mut cmd).expect("spawn_in_tree");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let poll = std::time::Duration::from_millis(10);
        let status = fw_core::child_wait::wait_child_until(
            &mut guard,
            deadline,
            poll,
            fw_core::child_wait::TimeoutPolicy::Detach,
        )
        .expect("try_wait_exited")
        .expect("child did not exit");
        assert!(status.success());
        // If `waitid(..., WNOWAIT)` kept the zombie pinned, `kill_process_group` stays armed
        // until `kill_and_wait` kills any surviving grandchildren and then reaps; if it fell
        // back to `Child::try_wait`, `kill_process_group` was already disarmed before returning.
        guard.kill_and_wait();
        assert!(!guard.kill_process_group);
    }
}
