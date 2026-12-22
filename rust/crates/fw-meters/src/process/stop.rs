//! Graceful process-tree stop with a bounded grace period and a survivor report.
//!
//! The order of steps is adapted from Hermes Agent
//! (`terminal_backends/process_registry_termination.py`, MIT License, Copyright (c) 2025
//! Nous Research, <https://github.com/NousResearch/hermes-agent>). See `NOTICE`.
//! 1. Ask only the parent to stop. Chromium and similar parents shut down their own
//!    children, and signalling those children first turns a clean exit into a crash.
//! 2. Wait up to [`STOP_GRACE_MS`].
//! 3. Kill the whole tree.
//! 4. Wait up to [`SURVIVOR_SETTLE_MS`] for the kill to land, then report survivors.
//!    Anything that cannot be checked is [`Survivors::Unknown`], never "none".
//!
//! Orbis kills through the Job Object or process group it created at spawn. It never
//! looks up a PID, so it needs neither `taskkill` nor a PID-reuse check.
//!
//! Limit on Unix: a descendant that calls `setsid` or `setpgid` leaves the process group.
//! It is neither killed nor counted.
#![forbid(unsafe_code)]

use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::ChildGuard;

/// How long a parent that accepted a stop request may take to exit.
pub const STOP_GRACE_MS: u64 = 750;
/// How long to wait after the kill before remaining processes count as survivors.
pub const SURVIVOR_SETTLE_MS: u64 = 800;
/// Interval between liveness checks in both waits.
pub const STOP_POLL_MS: u64 = 50;

/// Outcome of [`ChildGuard::request_stop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopRequest {
    /// The parent was signalled and may use the grace period.
    Signalled,
    /// This platform or child has no graceful stop. Kill without waiting.
    Unsupported,
    /// The parent had already exited. Descendants may still be running.
    AlreadyExited,
}

/// Processes left in the tree after a kill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "status", content = "count", rename_all = "snake_case")]
pub enum Survivors {
    /// The whole contained tree is gone.
    None,
    /// This many processes were still running when the settle time ended.
    Some(u32),
    /// The tree could not be checked. Never treat this as zero.
    #[default]
    Unknown,
}

impl Survivors {
    /// Text for a status line. `None` when the tree is confirmed gone.
    pub fn note(self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Some(1) => Some("1 process still running after kill".to_owned()),
            Self::Some(count) => Some(format!("{count} processes still running after kill")),
            Self::Unknown => Some("process exit could not be verified".to_owned()),
        }
    }
}

impl ChildGuard {
    /// Asks the parent process to exit, without blocking.
    ///
    /// Unix sends `SIGTERM` to the parent only. Windows has no equivalent for a
    /// console-free child, so it returns [`StopRequest::Unsupported`].
    pub fn request_stop(&mut self) -> StopRequest {
        match self.try_wait_exited() {
            Ok(Some(_)) => return StopRequest::AlreadyExited,
            Ok(None) => {}
            // Without a confirmed unreaped child, its PID must not be signalled.
            Err(_) => return StopRequest::Unsupported,
        }
        #[cfg(unix)]
        if super::group::terminate_process(self.child.id()) {
            return StopRequest::Signalled;
        }
        StopRequest::Unsupported
    }

    /// Kills the process tree, reaps the parent and reports what is left.
    ///
    /// Blocks for up to [`SURVIVOR_SETTLE_MS`]; it returns as soon as the tree is gone.
    /// A second call, or a call after [`Self::terminate_tree`], reports
    /// [`Survivors::Unknown`] because the containment handle is already released.
    #[cfg(windows)]
    pub fn kill_and_report(&mut self) -> Survivors {
        let Some(job) = self.job.take() else {
            self.kill_and_wait();
            return Survivors::Unknown;
        };
        // Killing empties the job's own process list, so hold the processes first.
        let tracked = job.total_processes().and_then(|total| Ok((total, job.members()?)));
        if job.terminate().is_err() {
            // Closing the job still kills its members.
            drop(job);
            self.kill_and_wait();
            return Survivors::Unknown;
        }
        let deadline = Instant::now() + Duration::from_millis(SURVIVOR_SETTLE_MS);
        let Ok((total, members)) = tracked else {
            self.kill_and_wait();
            return Survivors::Unknown;
        };
        let running = members.wait_exited(deadline);
        let parent_exited = matches!(self.child.try_wait(), Ok(Some(_)));
        if running > 0 || !parent_exited {
            return Survivors::Some(running.max(1));
        }
        // A process that joined after the first count was killed but never watched.
        if job.total_processes().ok() == Some(total) {
            Survivors::None
        } else {
            Survivors::Unknown
        }
    }

    /// Kills the process tree, reaps the parent and reports what is left.
    ///
    /// Blocks for up to [`SURVIVOR_SETTLE_MS`]; it returns as soon as the tree is gone.
    /// A process group can be probed but not counted, so anything short of confirmed
    /// absence is [`Survivors::Unknown`]. That includes a second call and a child that
    /// was not spawned in its own group.
    #[cfg(unix)]
    pub fn kill_and_report(&mut self) -> Survivors {
        let contained = self.kill_process_group;
        let pgid = self.child.id();
        self.terminate_tree();
        let deadline = Instant::now() + Duration::from_millis(SURVIVOR_SETTLE_MS);
        loop {
            // Reap first: an unreaped parent keeps its own group alive.
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                if !contained {
                    return Survivors::Unknown;
                }
                if super::group::is_gone(pgid) {
                    return Survivors::None;
                }
            }
            if Instant::now() >= deadline {
                return Survivors::Unknown;
            }
            thread::sleep(Duration::from_millis(STOP_POLL_MS));
        }
    }

    /// Kills the child. This platform has no tree containment to check.
    #[cfg(not(any(windows, unix)))]
    pub fn kill_and_report(&mut self) -> Survivors {
        self.kill_and_wait();
        Survivors::Unknown
    }
}

/// Stops the child in `slot` gracefully, then kills what is left of its tree.
///
/// The lock is held only for single checks, never while waiting, so other threads can
/// still reach the child during the grace period. The guard is taken out of the slot
/// before the kill. Returns `None` when the slot is empty or its lock is poisoned.
pub fn stop_and_report(slot: &Mutex<Option<ChildGuard>>) -> Option<Survivors> {
    let request = slot.lock().ok()?.as_mut()?.request_stop();
    if request == StopRequest::Signalled {
        let deadline = Instant::now() + Duration::from_millis(STOP_GRACE_MS);
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(STOP_POLL_MS));
            if !matches!(slot.lock().ok()?.as_mut()?.try_wait_exited(), Ok(None)) {
                break;
            }
        }
    }
    kill_slot_and_report(slot)
}

/// Kills the tree in `slot` at once, for timeouts and other paths without a grace period.
///
/// Returns `None` when the slot is empty or its lock is poisoned.
pub fn kill_slot_and_report(slot: &Mutex<Option<ChildGuard>>) -> Option<Survivors> {
    let mut guard = slot.lock().ok()?.take()?;
    Some(guard.kill_and_report())
}

#[cfg(test)]
mod tests;
