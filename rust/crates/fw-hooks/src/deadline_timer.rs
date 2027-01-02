//! Deadline guard for the one-shot hook shim (PERF-25).
//!
//! Windows uses `CreateTimerQueueTimer` to avoid a per-invocation watchdog
//! thread. Non-Windows platforms spawn a dedicated `"hook-deadline"` thread
//! whose `process::exit` wakes killable NFS/FUSE/9p waits that a single-threaded
//! `SIGALRM` handler cannot interrupt. Expiry is fail-closed: an enforcing hook
//! exits 2 and an advisory hook exits 0. Neither path joins the stalled hook,
//! so blocked stdin, filesystem calls and locks are covered.

use fw_hooks::guards::deadline::enforcing;
use std::io::{self, Write};
use std::time::Duration;

const BLOCK_EXIT_CODE: i32 = 2;
const BLOCK_MESSAGE: &[u8] = b"PreToolUse guard deadline exceeded. Tool call blocked.\n";

/// Disarms the deadline when dropped.
pub(crate) use imp::Timer as Armed;

/// Arm a one-shot deadline `remaining` from now. A timer that cannot be armed
/// expires at once.
pub(crate) fn arm(remaining: Duration) -> Armed {
    Armed::start(remaining).unwrap_or_else(|| expire())
}

// Read at expiry: guard configuration can turn enforcement on after arming.
fn exit_code() -> i32 {
    if enforcing() { BLOCK_EXIT_CODE } else { 0 }
}

fn expire() -> ! {
    let code = exit_code();
    if code != 0 {
        let _ = io::stderr().write_all(BLOCK_MESSAGE);
    }
    std::process::exit(code);
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "audited FFI module: OS timer arm and disarm")]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Threading::{
        CreateTimerQueueTimer, DeleteTimerQueueTimer, WT_EXECUTEONLYONCE,
    };

    #[must_use = "dropping this disarms the deadline"]
    pub(crate) struct Timer(HANDLE);

    unsafe extern "system" fn on_expiry(_context: *mut c_void, _timer_fired: bool) {
        super::expire();
    }

    impl Timer {
        pub(super) fn start(remaining: Duration) -> Option<Self> {
            // Round up so the timer never fires before the budget ends.
            let due_ms = u32::try_from(remaining.as_micros().div_ceil(1_000)).unwrap_or(u32::MAX);
            let mut handle: HANDLE = null_mut();
            // SAFETY: `handle` is a live out-pointer, a null queue selects the
            // process default queue and `on_expiry` never reads its context.
            let created = unsafe {
                CreateTimerQueueTimer(
                    &mut handle,
                    null_mut(),
                    Some(on_expiry),
                    null(),
                    due_ms,
                    0,
                    WT_EXECUTEONLYONCE,
                )
            };
            (created != 0).then(|| Self(handle))
        }
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            // SAFETY: the handle came from `CreateTimerQueueTimer` on the
            // default queue and is deleted only here. INVALID_HANDLE_VALUE
            // waits for a callback that already started, so a racing normal
            // exit cannot override an expiry.
            unsafe { DeleteTimerQueueTimer(null_mut(), self.0, INVALID_HANDLE_VALUE) };
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    #[must_use = "dropping this disarms the deadline"]
    pub(crate) struct Timer(Arc<AtomicBool>);

    impl Timer {
        pub(super) fn start(remaining: Duration) -> Option<Self> {
            let disarmed = Arc::new(AtomicBool::new(false));
            let cancelled = Arc::clone(&disarmed);
            thread::Builder::new()
                .name("hook-deadline".into())
                .spawn(move || {
                    thread::sleep(remaining);
                    if !cancelled.load(Ordering::Acquire) {
                        super::expire();
                    }
                })
                .ok()?;
            Some(Self(disarmed))
        }
    }

    impl Drop for Timer {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fw_hooks::guards::deadline::set_enforcing;
    use std::process::{Command, Output};
    use std::thread::sleep;

    const PROBE_TEST: &str = "deadline_timer::tests::probe";
    const EXPIRY_BUDGET: Duration = Duration::from_millis(100);
    const DISARM_BUDGET: Duration = Duration::from_millis(1_000);
    const PAST_DISARM_BUDGET: Duration = Duration::from_millis(1_500);
    const NEVER_FIRED_AFTER: Duration = Duration::from_secs(30);

    // A no-op in the normal run. `run_probe` re-executes it in a child process
    // because expiry terminates the whole process.
    #[test]
    fn probe() {
        let Ok(scenario) = std::env::var("ORBIS_DEADLINE_PROBE") else {
            return;
        };
        set_enforcing(scenario != "advisory");
        match scenario.as_str() {
            "disarm" => {
                drop(arm(DISARM_BUDGET));
                sleep(PAST_DISARM_BUDGET);
                println!("probe survived");
            }
            other => {
                let budget = if other == "spent" {
                    Duration::ZERO
                } else {
                    EXPIRY_BUDGET
                };
                let _armed = arm(budget);
                sleep(NEVER_FIRED_AFTER);
                std::process::exit(1);
            }
        }
    }

    fn probe_command(scenario: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", PROBE_TEST, "--nocapture", "--test-threads=1"])
            .env("ORBIS_DEADLINE_PROBE", scenario);
        command
    }

    fn run_probe(scenario: &str) -> Output {
        probe_command(scenario).output().unwrap()
    }

    fn assert_blocked(output: &Output) {
        assert_eq!(output.status.code(), Some(BLOCK_EXIT_CODE));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("deadline exceeded"),
            "{output:?}"
        );
    }

    #[test]
    fn expired_enforcing_deadline_exits_two() {
        assert_blocked(&run_probe("enforcing"));
    }

    #[test]
    fn spent_budget_still_fires() {
        assert_blocked(&run_probe("spent"));
    }

    #[test]
    fn expired_advisory_deadline_exits_zero_quietly() {
        let output = run_probe("advisory");
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("deadline"));
    }

    #[test]
    fn dropped_deadline_never_fires() {
        let output = run_probe("disarm");
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("probe survived"));
    }
}
