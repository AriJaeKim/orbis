// Portions derived from pingdotgg/t3code (https://github.com/pingdotgg/t3code)
// under the MIT License — Copyright (c) 2026 T3 Tools Inc. See NOTICE.

use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Bridges gaps between back-to-back agent or scheduled runs so an idle host
/// does not sleep mid-queue.
pub const DEFAULT_RELEASE_GRACE_SECS: u64 = 60;

const KEEP_AWAKE_THREAD_NAME: &str = "fw-keep-awake";

#[cfg(target_os = "linux")]
const KEEP_AWAKE_WHO: &str = "Orbis";
#[cfg(target_os = "linux")]
const KEEP_AWAKE_WHY: &str = "Agents are working";

/// Low-level OS sleep inhibitor. Always driven from a single dedicated worker
/// thread so thread-affine APIs such as Windows `SetThreadExecutionState` stay
/// valid across `acquire` and `release`.
pub trait SleepInhibitor: Send + 'static {
    fn acquire(&mut self) -> Result<(), String>;
    fn release(&mut self);
}

#[derive(Default)]
pub struct PlatformSleepInhibitor {
    #[cfg(target_os = "windows")]
    held: bool,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    child: Option<std::process::Child>,
}

impl PlatformSleepInhibitor {
    pub fn new() -> Self {
        Self::default()
    }
}

#[cfg(target_os = "windows")]
impl SleepInhibitor for PlatformSleepInhibitor {
    #[allow(unsafe_code, reason = "asks Windows to stay awake")]
    fn acquire(&mut self) -> Result<(), String> {
        use windows_sys::Win32::System::Power::{
            ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
        };
        if self.held {
            return Ok(());
        }
        // SAFETY: SetThreadExecutionState is a standard Win32 call with no pointer arguments.
        let prev = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        if prev == 0 {
            return Err("SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) failed".into());
        }
        self.held = true;
        Ok(())
    }

    #[allow(unsafe_code, reason = "clears the stay-awake request")]
    fn release(&mut self) {
        use windows_sys::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};
        if !self.held {
            return;
        }
        // SAFETY: SetThreadExecutionState has no pointer arguments. This clears the acquire request.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        self.held = false;
    }
}

#[cfg(target_os = "macos")]
impl SleepInhibitor for PlatformSleepInhibitor {
    fn acquire(&mut self) -> Result<(), String> {
        use std::process::Stdio;
        if self.child.is_some() {
            return Ok(());
        }
        let pid = std::process::id().to_string();
        let child = fw_core::child_env::command("/usr/bin/caffeinate", fw_core::child_env::Child::Tool)
            .args(["-i", "-w", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn caffeinate: {e}"))?;
        self.child = Some(child);
        Ok(())
    }

    fn release(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn macos_caffeinate_is_owned_and_reaped() {
    let mut inhibitor = PlatformSleepInhibitor::new();
    inhibitor.acquire().unwrap();
    let child = inhibitor.child.as_mut().unwrap();
    assert!(child.try_wait().unwrap().is_none());
    let pid = child.id();
    inhibitor.acquire().unwrap();
    assert_eq!(inhibitor.child.as_ref().unwrap().id(), pid);
    inhibitor.release();
    assert!(inhibitor.child.is_none());
}

#[cfg(any(target_os = "linux", test))]
const WSL_ARGS: [&str; 5] = ["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command"];

#[test]
fn wsl_hides_the_window_before_the_script() {
    assert!(WSL_ARGS.ends_with(&["-WindowStyle", "Hidden", "-Command"]));
}

#[cfg(target_os = "linux")]
fn is_wsl() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.to_ascii_lowercase().contains("microsoft"))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
impl SleepInhibitor for PlatformSleepInhibitor {
    fn acquire(&mut self) -> Result<(), String> {
        use std::process::Stdio;
        if self.child.is_some() {
            return Ok(());
        }
        let child = if is_wsl() {
            // logind inside WSL cannot block Windows sleep; hold via powershell.exe
            // until its stdin pipe closes (including if this daemon exits).
            let script = "$t = Add-Type -Name Power -Namespace Orbis -PassThru -MemberDefinition '[DllImport(\"kernel32.dll\")] public static extern uint SetThreadExecutionState(uint f);'; [void]$t::SetThreadExecutionState([uint32]2147483649); [void][Console]::In.ReadToEnd()";
            fw_core::child_env::command("powershell.exe", fw_core::child_env::Child::Tool)
                .args(WSL_ARGS).arg(script)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("failed to spawn WSL powershell.exe keep-awake: {e}"))?
        } else {
            let pid = std::process::id().to_string();
            fw_core::child_env::command("systemd-inhibit", fw_core::child_env::Child::Tool)
                .args([
                    "--what=sleep",
                    &format!("--who={KEEP_AWAKE_WHO}"),
                    &format!("--why={KEEP_AWAKE_WHY}"),
                    "--mode=block",
                    "sh",
                    "-c",
                    "exec tail --pid=\"$0\" -f /dev/null",
                    &pid,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("failed to spawn systemd-inhibit: {e}"))?
        };
        self.child = Some(child);
        Ok(())
    }

    fn release(&mut self) {
        if let Some(mut child) = self.child.take() {
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
impl SleepInhibitor for PlatformSleepInhibitor {
    fn acquire(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn release(&mut self) {}
}

impl Drop for PlatformSleepInhibitor {
    fn drop(&mut self) {
        self.release();
    }
}

struct KeepAwakeState {
    active_count: usize,
    enabled: bool,
    held: bool,
    stop: bool,
    release_deadline: Option<Instant>,
}

/// Keeps the host awake while at least one [`KeepAwakeGuard`] is alive, plus a
/// configurable grace period after the last guard drops so back-to-back runs
/// do not lose the sleep lock in between.
pub struct KeepAwake {
    state: Mutex<KeepAwakeState>,
    wake: Condvar,
    release_grace: Duration,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl std::fmt::Debug for KeepAwake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("KeepAwake")
            .field("active_count", &guard.active_count)
            .field("enabled", &guard.enabled)
            .field("held", &guard.held)
            .field("release_grace", &self.release_grace)
            .finish()
    }
}

impl KeepAwake {
    /// Start a production [`KeepAwake`] controller with [`PlatformSleepInhibitor`].
    pub fn new(release_grace: Duration) -> Arc<Self> {
        Self::with_inhibitor(PlatformSleepInhibitor::new(), release_grace)
    }

    /// Start a [`KeepAwake`] controller with a custom [`SleepInhibitor`]
    /// (useful for deterministic unit tests).
    pub fn with_inhibitor<I: SleepInhibitor>(inhibitor: I, release_grace: Duration) -> Arc<Self> {
        let controller = Arc::new(Self {
            state: Mutex::new(KeepAwakeState {
                active_count: 0,
                enabled: true,
                held: false,
                stop: false,
                release_deadline: None,
            }),
            wake: Condvar::new(),
            release_grace,
            worker: Mutex::new(None),
        });
        let worker_ref = Arc::clone(&controller);
        let handle = thread::Builder::new()
            .name(KEEP_AWAKE_THREAD_NAME.into())
            .spawn(move || worker_ref.run_loop(inhibitor))
            .ok();
        if let Ok(mut slot) = controller.worker.lock() {
            *slot = handle;
        }
        controller
    }

    /// Acquire a sleep-inhibitor guard. Dropping the guard releases the hold
    /// after `release_grace` unless another guard is acquired first.
    pub fn acquire(self: &Arc<Self>) -> KeepAwakeGuard {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_count = guard.active_count.saturating_add(1);
            guard.release_deadline = None;
            self.wake.notify_all();
        }
        KeepAwakeGuard {
            controller: Arc::clone(self),
        }
    }

    /// Enable or disable sleep inhibition. Disabling immediately drops any
    /// active OS hold without waiting for the grace period.
    pub fn set_enabled(&self, enabled: bool) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.enabled != enabled {
            guard.enabled = enabled;
            if !enabled {
                guard.release_deadline = None;
            }
            self.wake.notify_all();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).enabled
    }

    pub fn is_held(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).held
    }

    pub fn active_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_count
    }

    /// Stop the worker thread and release any active OS sleep hold.
    pub fn shutdown(&self) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.stop = true;
            self.wake.notify_all();
        }
        if let Ok(mut slot) = self.worker.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
    }

    fn release_guard(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.active_count = guard.active_count.saturating_sub(1);
        if guard.active_count == 0 && guard.held {
            guard.release_deadline = Some(Instant::now() + self.release_grace);
        }
        self.wake.notify_all();
    }

    fn run_loop<I: SleepInhibitor>(&self, mut inhibitor: I) {
        loop {
            let action = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if guard.stop {
                        break LoopAction::Stop;
                    }
                    let want_now = guard.enabled && guard.active_count > 0;
                    if want_now {
                        guard.release_deadline = None;
                        if !guard.held {
                            break LoopAction::Acquire;
                        }
                        guard = self.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    if !guard.enabled && guard.held {
                        guard.release_deadline = None;
                        break LoopAction::Release;
                    }
                    if guard.held {
                        let deadline = guard
                            .release_deadline
                            .unwrap_or_else(|| Instant::now() + self.release_grace);
                        guard.release_deadline = Some(deadline);
                        let now = Instant::now();
                        if now >= deadline {
                            guard.release_deadline = None;
                            break LoopAction::Release;
                        }
                        let (next_guard, _) = self
                            .wake
                            .wait_timeout(guard, deadline.saturating_duration_since(now))
                            .unwrap_or_else(|e| e.into_inner());
                        guard = next_guard;
                        continue;
                    }
                    guard = self.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
            };

            match action {
                LoopAction::Acquire => match inhibitor.acquire() {
                    Ok(()) => {
                        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.held = true;
                        if !guard.enabled || guard.active_count == 0 {
                            guard.release_deadline = if guard.enabled {
                                Some(Instant::now() + self.release_grace)
                            } else {
                                None
                            };
                        }
                    }
                    Err(err) => {
                        eprintln!("fw-daemon: keep-awake acquire failed: {err}");
                        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = self
                            .wake
                            .wait_timeout(guard, Duration::from_secs(5))
                            .unwrap_or_else(|e| e.into_inner());
                    }
                },
                LoopAction::Release => {
                    inhibitor.release();
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.held = false;
                }
                LoopAction::Stop => {
                    inhibitor.release();
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.held = false;
                    return;
                }
            }
        }
    }
}

enum LoopAction {
    Acquire,
    Release,
    Stop,
}

/// RAII guard holding the host awake until dropped (plus the grace window).
pub struct KeepAwakeGuard {
    controller: Arc<KeepAwake>,
}

impl Drop for KeepAwakeGuard {
    fn drop(&mut self) {
        self.controller.release_guard();
    }
}

#[cfg(test)]
mod tests {
    use super::{KeepAwake, SleepInhibitor};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    struct MockInhibitor {
        acquires: Arc<AtomicUsize>,
        releases: Arc<AtomicUsize>,
    }

    impl SleepInhibitor for MockInhibitor {
        fn acquire(&mut self) -> Result<(), String> {
            self.acquires.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn release(&mut self) {
            self.releases.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn wait_until(timeout: Duration, predicate: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        predicate()
    }

    #[test]
    fn acquires_holds_across_grace_gap_and_releases_after_grace() {
        let acquires = Arc::new(AtomicUsize::new(0));
        let releases = Arc::new(AtomicUsize::new(0));
        let keep_awake = KeepAwake::with_inhibitor(
            MockInhibitor {
                acquires: Arc::clone(&acquires),
                releases: Arc::clone(&releases),
            },
            Duration::from_millis(80),
        );

        let g1 = keep_awake.acquire();
        assert!(wait_until(Duration::from_secs(1), || keep_awake.is_held()));
        assert_eq!(acquires.load(Ordering::SeqCst), 1);
        assert_eq!(releases.load(Ordering::SeqCst), 0);

        // Drop g1 and immediately acquire g2 within the 80ms grace window:
        // inhibitor must stay held without releasing/reacquiring.
        drop(g1);
        thread::sleep(Duration::from_millis(20));
        let g2 = keep_awake.acquire();
        assert!(keep_awake.is_held());
        assert_eq!(acquires.load(Ordering::SeqCst), 1);
        assert_eq!(releases.load(Ordering::SeqCst), 0);

        // Drop g2 and wait past the grace window: inhibitor releases once.
        drop(g2);
        assert!(wait_until(Duration::from_secs(1), || !keep_awake.is_held()));
        assert_eq!(acquires.load(Ordering::SeqCst), 1);
        assert_eq!(releases.load(Ordering::SeqCst), 1);

        keep_awake.shutdown();
    }

    #[test]
    fn disabling_releases_immediately_and_reenabling_reacquires() {
        let acquires = Arc::new(AtomicUsize::new(0));
        let releases = Arc::new(AtomicUsize::new(0));
        let keep_awake = KeepAwake::with_inhibitor(
            MockInhibitor {
                acquires: Arc::clone(&acquires),
                releases: Arc::clone(&releases),
            },
            Duration::from_secs(60),
        );

        let _guard = keep_awake.acquire();
        assert!(wait_until(Duration::from_secs(1), || keep_awake.is_held()));
        assert_eq!(acquires.load(Ordering::SeqCst), 1);

        keep_awake.set_enabled(false);
        assert!(wait_until(Duration::from_secs(1), || !keep_awake.is_held()));
        assert_eq!(releases.load(Ordering::SeqCst), 1);

        keep_awake.set_enabled(true);
        assert!(wait_until(Duration::from_secs(1), || keep_awake.is_held()));
        assert_eq!(acquires.load(Ordering::SeqCst), 2);

        keep_awake.shutdown();
        assert!(!keep_awake.is_held());
    }
}
