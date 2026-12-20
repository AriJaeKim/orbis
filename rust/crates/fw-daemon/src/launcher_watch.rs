//! Launcher-loss watch for desktop- or supervisor-spawned daemon processes.
//!
//! Portions derived from `pingdotgg/t3code` (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! — specifically `apps/server/src/launcherWatch.ts`.
//!
//! When a desktop app or supervisor spawns `fw-daemon --run` as a managed child,
//! an unexpected crash of that launcher can leave an orphaned daemon holding
//! `daemon.lock` and blocking replacement launches. This watcher polls for
//! launcher loss, triggers graceful daemon shutdown, and escalates to a hard
//! exit if shutdown outlasts the grace period.

use std::env;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default interval between launcher liveness polls (matches t3code's 2 s interval).
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 2_000;
/// Grace period allowed for clean daemon shutdown before forcing exit (matches t3code's 5 s).
pub const DEFAULT_SHUTDOWN_GRACE_MS: u64 = 5_000;
/// Sleep quantum used while waiting for cancellation or grace expiry.
const WATCH_TICK_MS: u64 = 50;
/// Environment variable specifying an explicit parent/launcher PID to watch (all platforms).
pub const LAUNCHER_PID_ENV_VAR: &str = "ORBIS_WATCH_LAUNCHER_PID";
/// Environment variable enabling POSIX parent-PID change detection (`1` / `true`).
pub const LAUNCHER_WATCH_ENV_VAR: &str = "ORBIS_WATCH_LAUNCHER";

/// Configuration for a [`LauncherWatchGuard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherWatchOptions {
    pub poll_interval: Duration,
    pub shutdown_grace: Duration,
}

impl Default for LauncherWatchOptions {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(DEFAULT_POLL_INTERVAL_MS),
            shutdown_grace: Duration::from_millis(DEFAULT_SHUTDOWN_GRACE_MS),
        }
    }
}

/// Active launcher-watch mode resolved from environment variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherWatchMode {
    /// Watch an explicit launcher PID until it exits (supported on Unix and Windows).
    ExplicitPid(u32),
    /// Watch for POSIX parent PID change (catches parent death and Linux subreaper adoption).
    PosixParentChange(u32),
}

/// RAII handle for the background launcher-watch thread.
///
/// Dropping the guard cancels the watcher (including any pending shutdown-grace
/// escalation) and joins the background thread.
pub struct LauncherWatchGuard {
    cancelled: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for LauncherWatchGuard {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Resolves whether launcher-loss watching should be enabled from env values.
///
/// Standalone services (Task Scheduler, systemd, launchd) leave these unset and
/// are unaffected. Desktop/supervisor launchers set either `ORBIS_WATCH_LAUNCHER_PID`
/// (all platforms) or `ORBIS_WATCH_LAUNCHER=1` (Unix parent-PID tracking).
pub fn resolve_watch_mode(
    pid_env: Option<&str>,
    flag_env: Option<&str>,
    startup_ppid: Option<u32>,
    is_windows: bool,
) -> Option<LauncherWatchMode> {
    if let Some(raw) = pid_env.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(pid) = raw.parse::<u32>()
            && pid > 1
        {
            return Some(LauncherWatchMode::ExplicitPid(pid));
        }
        return None;
    }

    let enabled = flag_env
        .map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !enabled || is_windows {
        return None;
    }
    let ppid = startup_ppid?;
    if ppid <= 1 {
        return None;
    }
    Some(LauncherWatchMode::PosixParentChange(ppid))
}

#[cfg(unix)]
fn current_parent_pid() -> Option<u32> {
    // SAFETY: `getppid` is always safe to call on Unix and cannot fail.
    let ppid = unsafe { libc::getppid() };
    u32::try_from(ppid).ok()
}

#[cfg(not(unix))]
fn current_parent_pid() -> Option<u32> {
    None
}

#[cfg(any(target_os = "linux", test))]
fn exited_proc_stat(stat: &[u8]) -> bool {
    // comm can contain spaces, closing parentheses and non-UTF8 bytes.
    stat.iter().rposition(|&byte| byte == b')')
        .is_some_and(|end| matches!(stat.get(end + 2), Some(b'Z' | b'X')))
}

#[test]
fn proc_stat_uses_state_after_final_paren() {
    assert!(exited_proc_stat(b"12 (test ) R) Z 1"));
    assert!(exited_proc_stat(b"12 (gone) X 1"));
    assert!(!exited_proc_stat(b"12 (test ) Z) S 1"));
    assert!(!exited_proc_stat(b"truncated"));
}

#[cfg(unix)]
pub(crate) fn is_process_alive(pid: u32) -> bool {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return false;
    };
    if raw_pid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    if std::fs::read(format!("/proc/{pid}/stat")).is_ok_and(|stat| exited_proc_stat(&stat)) {
        return false;
    }
    // SAFETY: `kill(pid, 0)` performs a signal-0 existence check without sending a signal.
    let rc = unsafe { libc::kill(raw_pid, 0) };
    if rc == 0 {
        return true;
    }
    matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM)
    )
}

#[cfg(windows)]
pub(crate) fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    if pid <= 1 {
        return false;
    }
    // SAFETY: `OpenProcess` with `PROCESS_SYNCHRONIZE` returns a handle or null;
    // any non-null handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let wait = WaitForSingleObject(handle, 0);
        CloseHandle(handle);
        wait == WAIT_TIMEOUT
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn is_process_alive(_pid: u32) -> bool {
    true
}

fn sleep_until_or_cancelled(duration: Duration, cancelled: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    let tick = Duration::from_millis(WATCH_TICK_MS);
    while !cancelled.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        thread::sleep((deadline - now).min(tick));
    }
    true
}

/// Spawns a launcher-watch thread using caller-supplied liveness probe and callbacks.
///
/// `is_launcher_alive` returns `true` while the launcher is present and `false` once
/// it has exited or changed. On loss, `on_loss` is invoked once, and if the guard is
/// not dropped within `options.shutdown_grace`, `on_grace_expired` is invoked.
pub fn spawn_watcher<P, L, E>(
    options: LauncherWatchOptions,
    mut is_launcher_alive: P,
    on_loss: L,
    on_grace_expired: E,
) -> LauncherWatchGuard
where
    P: FnMut() -> bool + Send + 'static,
    L: FnOnce() + Send + 'static,
    E: FnOnce() + Send + 'static,
{
    let cancelled = Arc::new(AtomicBool::new(false));
    let thread_cancelled = Arc::clone(&cancelled);
    let handle = thread::Builder::new()
        .name("orbis-launcher-watch".to_string())
        .spawn(move || {
            while !thread_cancelled.load(Ordering::SeqCst) {
                if !is_launcher_alive() {
                    on_loss();
                    if !sleep_until_or_cancelled(options.shutdown_grace, &thread_cancelled) {
                        on_grace_expired();
                    }
                    return;
                }
                if sleep_until_or_cancelled(options.poll_interval, &thread_cancelled) {
                    return;
                }
            }
        })
        .ok();
    LauncherWatchGuard { cancelled, handle }
}

/// Starts the launcher-loss watcher if configured via environment variables.
///
/// When launcher loss is detected, requests graceful daemon shutdown via
/// [`crate::runtime::request_shutdown`] and exits with code `1` if shutdown
/// exceeds [`DEFAULT_SHUTDOWN_GRACE_MS`].
pub fn start_from_env() -> Option<LauncherWatchGuard> {
    let pid_env = env::var(LAUNCHER_PID_ENV_VAR).ok();
    let flag_env = env::var(LAUNCHER_WATCH_ENV_VAR).ok();
    let mode = resolve_watch_mode(
        pid_env.as_deref(),
        flag_env.as_deref(),
        current_parent_pid(),
        cfg!(windows),
    )?;
    let options = LauncherWatchOptions::default();
    let probe: Box<dyn FnMut() -> bool + Send> = match mode {
        LauncherWatchMode::ExplicitPid(pid) => Box::new(move || is_process_alive(pid)),
        LauncherWatchMode::PosixParentChange(expected_ppid) => {
            Box::new(move || current_parent_pid() == Some(expected_ppid))
        }
    };
    Some(spawn_watcher(
        options,
        probe,
        crate::runtime::request_shutdown,
        || std::process::exit(1),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn resolve_watch_mode_skips_init_windows_flag_and_unset_env() {
        assert_eq!(resolve_watch_mode(None, None, Some(42), false), None);
        assert_eq!(resolve_watch_mode(None, Some("1"), Some(1), false), None);
        assert_eq!(resolve_watch_mode(None, Some("1"), Some(0), false), None);
        assert_eq!(resolve_watch_mode(None, Some("1"), Some(42), true), None);
        assert_eq!(
            resolve_watch_mode(None, Some("1"), Some(42), false),
            Some(LauncherWatchMode::PosixParentChange(42))
        );
        assert_eq!(
            resolve_watch_mode(Some("1234"), None, None, true),
            Some(LauncherWatchMode::ExplicitPid(1234))
        );
        assert_eq!(resolve_watch_mode(Some("1"), None, None, true), None);
        assert_eq!(resolve_watch_mode(Some("bad"), None, None, false), None);
    }

    #[test]
    fn watch_triggers_on_loss_and_skips_hard_exit_when_dropped_in_grace() {
        let polls = Arc::new(AtomicUsize::new(0));
        let loss_called = Arc::new(AtomicBool::new(false));
        let hard_exit_called = Arc::new(AtomicBool::new(false));

        let p = Arc::clone(&polls);
        let l = Arc::clone(&loss_called);
        let e = Arc::clone(&hard_exit_called);

        let guard = spawn_watcher(
            LauncherWatchOptions {
                poll_interval: Duration::from_millis(10),
                shutdown_grace: Duration::from_millis(500),
            },
            move || p.fetch_add(1, Ordering::SeqCst) < 2,
            move || l.store(true, Ordering::SeqCst),
            move || e.store(true, Ordering::SeqCst),
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        while !loss_called.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(loss_called.load(Ordering::SeqCst));
        drop(guard);
        assert!(!hard_exit_called.load(Ordering::SeqCst));
    }

    #[test]
    fn watch_triggers_grace_expiry_when_shutdown_stalls() {
        let loss_called = Arc::new(AtomicBool::new(false));
        let hard_exit_called = Arc::new(AtomicBool::new(false));

        let l = Arc::clone(&loss_called);
        let e = Arc::clone(&hard_exit_called);

        let _guard = spawn_watcher(
            LauncherWatchOptions {
                poll_interval: Duration::from_millis(10),
                shutdown_grace: Duration::from_millis(40),
            },
            || false,
            move || l.store(true, Ordering::SeqCst),
            move || e.store(true, Ordering::SeqCst),
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        while !hard_exit_called.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(loss_called.load(Ordering::SeqCst));
        assert!(hard_exit_called.load(Ordering::SeqCst));
    }

    #[test]
    fn watch_cancels_cleanly_while_launcher_stays_alive() {
        let loss_called = Arc::new(AtomicBool::new(false));
        let hard_exit_called = Arc::new(AtomicBool::new(false));

        let l = Arc::clone(&loss_called);
        let e = Arc::clone(&hard_exit_called);

        let guard = spawn_watcher(
            LauncherWatchOptions {
                poll_interval: Duration::from_millis(15),
                shutdown_grace: Duration::from_millis(40),
            },
            || true,
            move || l.store(true, Ordering::SeqCst),
            move || e.store(true, Ordering::SeqCst),
        );

        thread::sleep(Duration::from_millis(60));
        drop(guard);
        assert!(!loss_called.load(Ordering::SeqCst));
        assert!(!hard_exit_called.load(Ordering::SeqCst));
    }
}
