//! `fw-daemon --supervise`: keeps one daemon child running.
//!
//! The child runs in a kill-on-close job (Windows) or its own process group (Unix), so it
//! never outlives the supervisor. A crash is followed by a decorrelated-jitter pause of 1 s
//! to 300 s. Exit 75 (another daemon owns the state directory) ends supervision, and exit
//! 76 (restart requested) starts the next child at once.
//!
//! Each start asks [`super::slots`] which executable to run. A slot that was just installed
//! runs on trial: see [`trial`].
#![forbid(unsafe_code)]

use super::{STOP_MARKER_FILE, notify, run_child_args, slots};
use crate::{
    launcher_watch::{LAUNCHER_PID_ENV_VAR, is_process_alive},
    runtime::{EXIT_ALREADY_RUNNING, EXIT_RESTART_REQUESTED, shutdown_requested},
    storage::{
        ensure_dir_no_reparse, is_locked, lock, regular_exists_no_follow, verify_file_no_reparse,
    },
};
use fw_meters::{ChildGuard, StopRequest};
use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

mod trial;

/// State directory of the supervisor that started this process.
const SUPERVISED_DIR_ENV_VAR: &str = "ORBIS_SUPERVISED_STATE_DIR";
const LOCK_FILE: &str = "supervisor.lock";

const BACKOFF_BASE: Duration = Duration::from_secs(1);
const BACKOFF_CAP: Duration = Duration::from_secs(300);
/// Upper bound of the next pause, as a multiple of the last one.
const BACKOFF_GROWTH: u32 = 3;
/// A child that ran this long was healthy, so its crash starts a new backoff series.
const STABLE_UPTIME: Duration = Duration::from_secs(300);
/// A requested restart after a shorter run counts towards [`MAX_RAPID_RESTARTS`].
const RAPID_UPTIME: Duration = Duration::from_secs(1);
/// Requested restarts in quick succession before they are treated as crashes.
const MAX_RAPID_RESTARTS: u32 = 5;
const POLL: Duration = Duration::from_millis(100);
/// Time for the child to shut down after `SIGTERM`. Below launchd's `ExitTimeOut`.
const STOP_GRACE: Duration = Duration::from_secs(20);
/// A previous supervisor may be releasing its lock, or a probe checking the drain lock.
const LOCK_ATTEMPTS: u32 = 5;

/// Why supervision ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A signal, `--stop`, or a daemon that finished normally.
    Stopped,
    /// Another supervisor or daemon owns the state directory.
    AlreadyRunning,
}

/// One answer of the child's health endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    Healthy,
    /// It answered, but not as a healthy daemon of the expected version.
    Unhealthy,
    /// No answer yet.
    NotReady,
}

enum Ended {
    /// The exit code is `None` after a kill by signal, or when the child never started.
    Exited(Option<i32>),
    StopRequested,
}

/// Everything the supervisor does to the outside world. Tests replace it.
trait Host {
    /// Monotonic time since an arbitrary start.
    fn now(&self) -> Duration;
    fn pause(&mut self, duration: Duration);
    /// This process received a termination signal.
    fn signalled(&mut self) -> bool;
    /// The child can see `--stop` itself or has announced its own shutdown.
    fn stop_marker(&mut self) -> bool;
    fn stop_requested(&mut self) -> bool {
        self.signalled() || self.stop_marker()
    }
    fn spawn(&mut self, exe: &Path) -> io::Result<()>;
    /// `Some(code)` once the child ended.
    fn exited(&mut self) -> io::Result<Option<Option<i32>>>;
    /// Ends the child's whole process tree and waits for it.
    fn kill(&mut self);
    fn request_stop(&mut self) -> StopRequest;
    fn probe(&mut self, version: &str) -> Probe;
    /// Uniform random duration in `[low, high]`.
    fn jitter(&mut self, low: Duration, high: Duration) -> Duration;
    /// No child is running, so the supervisor itself reports to the service manager.
    fn keep_alive(&mut self);
}

fn supervise(host: &mut dyn Host, dir: &Path, base: &Path) -> io::Result<Outcome> {
    let mut backoff = BACKOFF_BASE;
    let mut rapid_restarts = 0;
    loop {
        if host.stop_requested() {
            return Ok(Outcome::Stopped);
        }
        let started = host.now();
        let Some(ended) = run_once(host, dir, base)? else {
            // Rolled back: the previous daemon starts without a pause.
            continue;
        };
        let uptime = host.now().saturating_sub(started);
        let code = match ended {
            Ended::StopRequested => {
                shut_down(host);
                return Ok(Outcome::Stopped);
            }
            Ended::Exited(code) => code,
        };
        match code.map(u8::try_from) {
            Some(Ok(0)) => return Ok(Outcome::Stopped),
            Some(Ok(EXIT_ALREADY_RUNNING)) => return Ok(Outcome::AlreadyRunning),
            Some(Ok(EXIT_RESTART_REQUESTED)) => {
                rapid_restarts = if uptime < RAPID_UPTIME { rapid_restarts + 1 } else { 0 };
                if rapid_restarts <= MAX_RAPID_RESTARTS {
                    backoff = BACKOFF_BASE;
                    continue;
                }
            }
            _ => rapid_restarts = 0,
        }
        if uptime >= STABLE_UPTIME {
            backoff = BACKOFF_BASE;
        }
        backoff = host.jitter(BACKOFF_BASE, backoff * BACKOFF_GROWTH).min(BACKOFF_CAP);
        eprintln!(
            "supervisor: the daemon ended with {code:?}; next start in {} ms",
            backoff.as_millis()
        );
        if !wait_out(host, backoff) {
            return Ok(Outcome::Stopped);
        }
    }
}

/// Runs one child to its end. `None` means its slot failed the trial and was rolled back.
fn run_once(host: &mut dyn Host, dir: &Path, base: &Path) -> io::Result<Option<Ended>> {
    let launch = slots::select(dir, base);
    let spawned = host.spawn(&launch.exe);
    let Some(version) = &launch.trial else {
        return match spawned {
            Ok(()) => watch(host).map(Some),
            Err(error) => {
                eprintln!("supervisor: cannot start the daemon: {error}");
                Ok(Some(Ended::Exited(None)))
            }
        };
    };
    let verdict = match spawned {
        Ok(()) => {
            let verdict = trial::run(host, version)?;
            // A stop can race the last probe. Leave the atomically counted trial pending.
            if host.stop_requested() {
                return Ok(Some(Ended::StopRequested));
            }
            verdict
        }
        Err(error) => {
            eprintln!("supervisor: cannot start daemon {version}: {error}");
            trial::Verdict::Failed("spawn_failed")
        }
    };
    match verdict {
        trial::Verdict::Healthy => {
            // An unrecorded success only repeats the trial at the next start.
            if let Err(error) = slots::commit(dir) {
                eprintln!("supervisor: cannot record daemon {version} as good: {error}");
            }
            watch(host).map(Some)
        }
        trial::Verdict::Ended(ended) => Ok(Some(ended)),
        trial::Verdict::Failed(reason) => {
            host.kill();
            eprintln!("supervisor: rolling back daemon {version}: {reason}");
            // `select` counts the attempts, so an unrecorded rollback cannot repeat forever.
            if let Err(error) = slots::roll_back(dir, reason) {
                eprintln!("supervisor: cannot record the rollback: {error}");
            }
            Ok(None)
        }
    }
}

/// Waits for the child. `--stop` is left to the child, which ends with code 0.
fn watch(host: &mut dyn Host) -> io::Result<Ended> {
    loop {
        if let Some(code) = host.exited()? {
            return Ok(Ended::Exited(code));
        }
        if host.signalled() {
            return Ok(Ended::StopRequested);
        }
        host.pause(POLL);
    }
}

/// A marker already asks the child to drain, even on hosts that cannot send SIGTERM.
fn shut_down(host: &mut dyn Host) {
    if host.stop_marker() || host.request_stop() == StopRequest::Signalled {
        let deadline = host.now() + STOP_GRACE;
        while host.now() < deadline && matches!(host.exited(), Ok(None)) {
            host.pause(POLL);
        }
    }
    host.kill();
}

/// False when a stop was requested during the pause.
fn wait_out(host: &mut dyn Host, pause: Duration) -> bool {
    let resume = host.now() + pause;
    while host.now() < resume {
        if host.stop_requested() {
            return false;
        }
        host.keep_alive();
        let left = resume.saturating_sub(host.now());
        host.pause(POLL.min(left));
    }
    true
}

struct Process {
    dir: PathBuf,
    staging: bool,
    origin: Instant,
    child: Option<ChildGuard>,
    trial_drain: Option<PathBuf>,
    next_keep_alive: Duration,
}

impl Process {
    fn new(dir: &Path, staging: bool) -> Self {
        Self {
            dir: dir.to_owned(),
            staging,
            origin: Instant::now(),
            child: None,
            trial_drain: None,
            next_keep_alive: Duration::ZERO,
        }
    }
}

/// The daemon itself, so it keeps the full environment.
fn child_command(exe: &Path, dir: &Path, staging: bool) -> Command {
    let mut command = Command::new(exe);
    // `tools.file_size` accepts only literal names here. A test compares them with the
    // constants that `is_parent` reads.
    command
        .args(run_child_args(dir, staging))
        .env("ORBIS_WATCH_LAUNCHER_PID", std::process::id().to_string())
        .env("ORBIS_SUPERVISED_STATE_DIR", dir)
        .stdin(Stdio::null());
    // The Windows supervisor has no console to share. systemd and launchd keep the log.
    #[cfg(windows)]
    command.stdout(Stdio::null()).stderr(Stdio::null());
    command
}

impl Host for Process {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn pause(&mut self, duration: Duration) {
        thread::sleep(duration);
    }

    fn signalled(&mut self) -> bool {
        shutdown_requested()
    }

    fn stop_marker(&mut self) -> bool {
        // An unreadable marker does not stop the daemon; the child checks it as well.
        regular_exists_no_follow(&self.dir.join(STOP_MARKER_FILE)).unwrap_or(false)
            || self.trial_drain.as_ref().is_some_and(|path| is_locked(path).unwrap_or(false))
    }

    fn spawn(&mut self, exe: &Path) -> io::Result<()> {
        // Dropping the previous guard ends what is left of the old process tree.
        self.child = None;
        verify_file_no_reparse(exe)?;
        self.trial_drain = slots::trial_drain_path(&self.dir);
        self.child = Some(ChildGuard::spawn_in_tree(&mut child_command(exe, &self.dir, self.staging))?);
        Ok(())
    }

    fn exited(&mut self) -> io::Result<Option<Option<i32>>> {
        match &mut self.child {
            None => Ok(Some(None)),
            Some(child) => Ok(child.try_wait_exited()?.map(|status| status.code())),
        }
    }

    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.kill_and_wait();
        }
    }

    fn request_stop(&mut self) -> StopRequest {
        self.child.as_mut().map_or(StopRequest::AlreadyExited, ChildGuard::request_stop)
    }

    fn probe(&mut self, version: &str) -> Probe {
        trial::probe(&self.dir, version)
    }

    fn jitter(&mut self, low: Duration, high: Duration) -> Duration {
        let mut bytes = [0; 8];
        // Without entropy, wait as long as allowed.
        if getrandom::fill(&mut bytes).is_err() {
            return high;
        }
        let share = u64::from_le_bytes(bytes) as f64 / u64::MAX as f64;
        low + high.saturating_sub(low).mul_f64(share)
    }

    fn keep_alive(&mut self) {
        if self.now() >= self.next_keep_alive {
            notify::send(notify::READY);
            notify::send(notify::WATCHDOG);
            self.next_keep_alive = self.now() + notify::PING_INTERVAL;
        }
    }
}

/// Supervises the daemon for `dir` until it is stopped. `base` is the installed executable.
pub fn run(dir: &Path, base: &Path, staging: bool) -> io::Result<Outcome> {
    ensure_dir_no_reparse(dir)?;
    let dir = std::path::absolute(dir)?;
    let Some(_lock) = lock_with_retry(&dir.join(LOCK_FILE))? else {
        return Ok(Outcome::AlreadyRunning);
    };
    let mut host = Process::new(&dir, staging);
    let outcome = supervise(&mut host, &dir, base);
    // systemd reports a `Type=notify` unit that ends without READY as a protocol failure.
    notify::send(notify::READY);
    notify::send(notify::STOPPING);
    outcome
}

/// A signal can reach only the daemon. Tell its supervisor before HTTP dispatch stops
/// without leaving the persistent `--stop` marker that would block a future start.
pub(crate) fn announce_trial_stop(dir: &Path) -> Option<crate::storage::FileLock> {
    if !is_parent(dir) {
        return None;
    }
    let path = slots::trial_drain_path(dir)?;
    lock_with_retry(&path).ok().flatten()
}

fn lock_with_retry(path: &Path) -> io::Result<Option<crate::storage::FileLock>> {
    for _ in 0..LOCK_ATTEMPTS {
        if let Some(held) = lock(path)? {
            return Ok(Some(held));
        }
        thread::sleep(POLL);
    }
    Ok(None)
}

/// True when the running daemon answers the probe that decides a trial.
pub(super) fn can_probe(dir: &Path) -> bool {
    trial::probe(dir, env!("CARGO_PKG_VERSION")) != Probe::NotReady
}

/// True while a supervisor owns `dir`.
pub(super) fn running(dir: &Path) -> io::Result<bool> {
    is_locked(&dir.join(LOCK_FILE))
}

/// True when a living supervisor started this process for `dir`.
pub(super) fn is_parent(dir: &Path) -> bool {
    started_by(
        dir,
        std::env::var_os(SUPERVISED_DIR_ENV_VAR).map(PathBuf::from).as_deref(),
        std::env::var(LAUNCHER_PID_ENV_VAR).ok().and_then(|pid| pid.parse().ok()),
    )
}

fn started_by(dir: &Path, supervised: Option<&Path>, pid: Option<u32>) -> bool {
    std::path::absolute(dir).is_ok_and(|dir| supervised == Some(dir.as_path()))
        && pid.is_some_and(is_process_alive)
}

#[cfg(test)]
mod tests;
