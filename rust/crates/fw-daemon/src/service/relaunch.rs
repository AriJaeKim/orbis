//! Starts the replacement daemon after a requested restart.
//!
//! The old daemon records `restart-intent.json` and starts this helper, then exits. The
//! helper waits for that exact process to end and starts the next one. A supervisor may
//! restart the daemon first; `daemon.lock` decides, so only one replacement runs.
#![forbid(unsafe_code)]

use super::{STOP_MARKER_FILE, command, control, launch};
use crate::{
    live_status,
    runtime::RelaunchPlan,
    storage::{atomic, invalid, lock, read, regular_exists_no_follow, remove_if_present},
};
use fw_core::storage::{
    own_start_time_s, process_dead, process_start_time_s, start_time_mismatch,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

/// How long the helper waits for the old process to exit, and then for the new heartbeat.
pub const RELAUNCH_WAIT_S: u64 = 90;
const POLL: Duration = Duration::from_millis(100);
const INTENT_FILE: &str = "restart-intent.json";
const RESULT_FILE: &str = "restart-result.json";
const MAX_RECORD_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Intent {
    request_id: String,
    pid: u32,
    start_time_s: Option<u64>,
    written: String,
}

impl Intent {
    fn of_this_process(request_id: &str) -> Self {
        Self {
            request_id: request_id.to_owned(),
            pid: std::process::id(),
            start_time_s: own_start_time_s(),
            written: chrono::Utc::now().to_rfc3339(),
        }
    }

    fn is_this_process(&self) -> bool {
        self.pid == std::process::id()
            && !start_time_mismatch(self.start_time_s, own_start_time_s())
    }

    fn process_gone(&self) -> bool {
        process_dead(self.pid)
            || start_time_mismatch(self.start_time_s, process_start_time_s(self.pid))
    }
}

/// How the helper finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Restarted,
    /// `--stop` ran after the restart was requested, so nothing was started.
    Stopped,
    OldProcessStillRunning,
    LaunchFailed,
    PendingHeartbeat,
}

fn intent(dir: &Path) -> io::Result<Option<Intent>> {
    let path = dir.join(INTENT_FILE);
    if !regular_exists_no_follow(&path)? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&read(
        &path,
        MAX_RECORD_BYTES,
    )?)?))
}

/// Records which process is being replaced and starts the helper that replaces it.
pub(crate) fn prepare(dir: &Path, request_id: &str, plan: &RelaunchPlan) -> io::Result<()> {
    let dir = std::path::absolute(dir)?;
    atomic(
        &dir.join(INTENT_FILE),
        &serde_json::to_vec(&Intent::of_this_process(request_id))?,
        None,
    )?;
    let mut helper = command(&plan.runner);
    helper
        .args(["--relaunch-after", request_id, "--state-dir"])
        .arg(&dir)
        .args(plan.staging.then_some("--staging"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut helper, 0);
    match helper.spawn() {
        Ok(_) => Ok(()),
        Err(error) => {
            withdraw(&dir);
            Err(error)
        }
    }
}

/// Drops the intent of this process, so an ordinary stop is not followed by a relaunch.
pub(crate) fn withdraw(dir: &Path) {
    if matches!(intent(dir), Ok(Some(found)) if found.is_this_process())
        && let Err(error) = remove_if_present(&dir.join(INTENT_FILE))
    {
        eprintln!("fw-daemon: cannot withdraw the restart: {error}");
    }
}

/// The latest finished restart, or `None` when there was none.
pub(crate) fn last_restart(dir: &Path) -> Option<Value> {
    // An intent from another process, read by a running daemon: that process was
    // replaced, and either the helper is still waiting or a supervisor was first.
    if let Ok(Some(found)) = intent(dir)
        && !found.is_this_process()
    {
        return Some(json!({
            "request_id": found.request_id,
            "outcome": Outcome::Restarted,
            "error": null,
            "finished_at": null,
        }));
    }
    serde_json::from_slice(&read(&dir.join(RESULT_FILE), MAX_RECORD_BYTES).ok()?).ok()
}

/// Body of the hidden `--relaunch-after` action.
pub fn run(dir: &Path, runner: &Path, request_id: &str, staging: bool) -> io::Result<Value> {
    run_with(
        dir,
        request_id,
        Duration::from_secs(RELAUNCH_WAIT_S),
        || launch(dir, runner, false, staging).map(drop),
    )
}

fn run_with(
    dir: &Path,
    request_id: &str,
    wait: Duration,
    start: impl FnOnce() -> io::Result<()>,
) -> io::Result<Value> {
    let intent = intent(dir)?
        .filter(|found| found.request_id == request_id)
        .ok_or_else(|| invalid("no matching restart intent"))?;
    let (outcome, error) = match replace(dir, &intent, wait, start) {
        Ok(outcome) => (outcome, None),
        Err(error) => (Outcome::LaunchFailed, Some(error.to_string())),
    };
    let result = json!({
        "request_id": request_id,
        "outcome": outcome,
        "error": error,
        "finished_at": chrono::Utc::now().to_rfc3339(),
    });
    atomic(&dir.join(RESULT_FILE), &serde_json::to_vec(&result)?, None)?;
    // A newer request may have replaced the intent while this helper was waiting.
    if self::intent(dir)?.is_some_and(|found| found == intent) {
        remove_if_present(&dir.join(INTENT_FILE))?;
    }
    Ok(result)
}

fn replace(
    dir: &Path,
    old: &Intent,
    wait: Duration,
    start: impl FnOnce() -> io::Result<()>,
) -> io::Result<Outcome> {
    let until = Instant::now() + wait;
    while !old.process_gone() {
        if Instant::now() >= until {
            return Ok(Outcome::OldProcessStillRunning);
        }
        thread::sleep(POLL);
    }
    let control = loop {
        match control(dir) {
            Ok(held) => break held,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < until =>
            {
                thread::sleep(POLL);
            }
            Err(error) => return Err(error),
        }
    };
    // Read under the control lock: `--stop` holds it while it writes its marker, and a
    // daemon that stopped for another reason withdrew the intent.
    if regular_exists_no_follow(&dir.join(STOP_MARKER_FILE))?
        || intent(dir)?.is_none_or(|found| found != *old)
    {
        return Ok(Outcome::Stopped);
    }
    // A held lock means a supervisor already started the replacement.
    let free = lock(&dir.join("daemon.lock"))?.is_some();
    if free {
        start()?;
    }
    let until = Instant::now() + wait;
    loop {
        if live_status(dir).is_ok_and(|status| status["pid"].as_u64() != Some(old.pid.into())) {
            return Ok(Outcome::Restarted);
        }
        if Instant::now() >= until {
            drop(control);
            return Ok(Outcome::PendingHeartbeat);
        }
        thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;

    const SHORT: Duration = Duration::from_millis(250);

    fn write(dir: &Path, intent: &Intent) {
        atomic(
            &dir.join(INTENT_FILE),
            &serde_json::to_vec(intent).unwrap(),
            None,
        )
        .unwrap();
    }

    /// This process with another start time: a reused PID, so the old daemon is gone.
    fn gone() -> Intent {
        Intent {
            start_time_s: Some(1),
            ..Intent::of_this_process("r1")
        }
    }

    #[test]
    fn helper_refuses_a_missing_or_different_request() {
        let dir = temp_root("fw-relaunch-mismatch");
        let never = || -> io::Result<()> { panic!("started without an intent") };
        assert!(run_with(&dir, "r1", SHORT, never).is_err());
        write(&dir, &gone());
        assert!(run_with(&dir, "other", SHORT, never).is_err());
        assert!(intent(&dir).unwrap().is_some());
        assert!(!dir.join(RESULT_FILE).exists());
    }

    #[test]
    fn helper_never_starts_beside_a_running_old_process() {
        let dir = temp_root("fw-relaunch-alive");
        write(&dir, &Intent::of_this_process("r1"));
        let result = run_with(&dir, "r1", SHORT, || panic!("old process is alive")).unwrap();
        assert_eq!(result["outcome"], "old_process_still_running");
        assert_eq!(last_restart(&dir).unwrap(), result);
    }

    #[test]
    fn helper_honors_a_stop_and_a_withdrawn_intent() {
        let dir = temp_root("fw-relaunch-stopped");
        write(&dir, &gone());
        atomic(&dir.join(STOP_MARKER_FILE), b"{}", None).unwrap();
        let result = run_with(&dir, "r1", SHORT, || panic!("stopped")).unwrap();
        assert_eq!(result["outcome"], "stopped");
        assert!(dir.join(STOP_MARKER_FILE).is_file());

        remove_if_present(&dir.join(STOP_MARKER_FILE)).unwrap();
        // The intent vanished between the first read and the control lock.
        let outcome = replace(&dir, &gone(), SHORT, || panic!("withdrawn")).unwrap();
        assert_eq!(outcome, Outcome::Stopped);
    }

    #[test]
    fn helper_starts_once_and_reports_launch_errors_and_missing_heartbeats() {
        let dir = temp_root("fw-relaunch-start");
        write(&dir, &gone());
        let result = run_with(&dir, "r1", SHORT, || Err(io::Error::other("no runner"))).unwrap();
        assert_eq!(result["outcome"], "launch_failed");
        assert_eq!(result["error"], "no runner");
        assert!(intent(&dir).unwrap().is_none());

        write(&dir, &gone());
        let mut starts = 0;
        let result = run_with(&dir, "r1", SHORT, || {
            starts += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!((starts, &result["outcome"]), (1, &json!("pending_heartbeat")));
    }

    #[test]
    fn helper_leaves_a_supervisor_restart_alone() {
        let dir = temp_root("fw-relaunch-supervised");
        write(&dir, &gone());
        let _held = lock(&dir.join("daemon.lock")).unwrap().expect("daemon lock");
        assert_eq!(last_restart(&dir).unwrap()["outcome"], "restarted");
        let result = run_with(&dir, "r1", SHORT, || panic!("already running")).unwrap();
        assert_eq!(result["outcome"], "pending_heartbeat");
    }

    #[test]
    fn withdraw_only_removes_the_intent_of_this_process() {
        let dir = temp_root("fw-relaunch-withdraw");
        write(&dir, &gone());
        withdraw(&dir);
        assert!(intent(&dir).unwrap().is_some());
        write(&dir, &Intent::of_this_process("r1"));
        assert!(last_restart(&dir).is_none(), "the restart has not happened yet");
        withdraw(&dir);
        assert!(intent(&dir).unwrap().is_none());
    }

    #[test]
    fn a_helper_that_cannot_start_leaves_no_intent() {
        let dir = temp_root("fw-relaunch-prepare");
        let plan = RelaunchPlan {
            runner: dir.join("missing-runner"),
            staging: false,
        };
        assert!(prepare(&dir, "r1", &plan).is_err());
        assert!(!dir.join(INTENT_FILE).exists());
    }
}
