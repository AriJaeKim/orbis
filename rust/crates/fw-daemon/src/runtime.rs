//! Daemon entry points and runtime configuration.

pub mod admission;
pub(crate) mod coach;
mod config;
mod daemon_loop;
mod delegate_runner;
pub(crate) mod drain;
mod idle_census;
mod options;
pub(crate) mod paths;
mod phone_pwa;
pub(crate) mod interrupt;
pub(crate) mod restart;
mod shutdown;
mod signals;
mod status;
mod web_host;

#[cfg(test)]
mod tests;

pub use crate::http::{ENVIRONMENT_PRODUCTION, ENVIRONMENT_STAGING, RuntimeEnvironment};
pub use crate::license::LicenseConfig;
pub use config::{
    DEFAULT_HTTP_PORT, HTTP_CONFIG_KEY, HttpConfig, STAGING_DEFAULT_HTTP_PORT,
    STAGING_STATE_SUBDIR, WORKTREES_CONFIG_KEY, resolve_skill_dir_for_state_dir,
};
pub use delegate_runner::{DELEGATE_RUNNER_CONFIG_KEY, DelegateRunnerConfig};
pub use options::{Options, RunOverrides};
pub use phone_pwa::{PHONE_PWA_CONFIG_KEY, PhonePwaRuntimeConfig};
pub use restart::RelaunchPlan;
pub use signals::{install_signals, request_shutdown};
pub(crate) use status::{clear_cloud_aliases, load_live_status, overlay_persisted_pacing_modes};
pub use web_host::{
    BUNDLED_WEB_UI_DIR, BUNDLED_WEB_UI_INDEX_FILENAME, WEB_HOST_CONFIG_KEY, WebHostRuntimeConfig,
    discover_bundled_web_ui_index, discover_bundled_web_ui_index_from,
};

use crate::{runner::AgentRunner, storage::read};
use daemon_loop::run_loop;
use serde_json::Value;
use signals::SIGNAL;
pub(crate) fn shutdown_requested() -> bool {
    SIGNAL.load(std::sync::atomic::Ordering::Acquire)
}
use std::{
    io,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub(crate) const HYGIENE_SIGNALS: crate::build_hygiene::StopSignals =
    crate::build_hygiene::StopSignals {
        estop: crate::estop::active,
        shutdown: shutdown_requested,
    };

/// Process exit code when `--run` finds another live daemon holding `daemon.lock`
/// (BSD `EX_TEMPFAIL`), so Task Scheduler and watchdogs can tell "already running"
/// from a crash loop. Success stays 0 and every error stays 1.
pub const EXIT_ALREADY_RUNNING: u8 = 75;

/// Process exit code of `--run` after a requested restart. It is a failure code so that
/// a supervisor which restarts on failure also brings the daemon back, and it differs from
/// [`EXIT_ALREADY_RUNNING`] so that a watchdog can tell the two apart.
pub const EXIT_RESTART_REQUESTED: u8 = 76;

/// How a daemon run ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// The loop ran and stopped (signal, stop flag or `stopped.json`), or the
    /// `stopped.json` marker kept it from starting.
    Finished,
    /// Another live process holds `daemon.lock`. The OS releases the lock when its
    /// holder exits, so a held lock always means a live owner.
    AlreadyRunning,
    /// The running work drained, and the relaunch helper starts the replacement.
    RestartRequested,
}
impl RunOutcome {
    /// The process exit code for this outcome.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Finished => 0,
            Self::AlreadyRunning => EXIT_ALREADY_RUNNING,
            Self::RestartRequested => EXIT_RESTART_REQUESTED,
        }
    }
}

/// Project the current saved Claude observation without running the daemon.
pub fn saved_meter(dir: &Path) -> io::Result<Value> {
    crate::poll::saved_claude(dir)
}

pub fn run(dir: &Path, interval: Duration) -> io::Result<RunOutcome> {
    run_configured(dir, interval, RunOverrides::default())
}

fn bind_skill_state(dir: &Path, demo_mode: bool) -> io::Result<Option<crate::shared_skills::Scope>> {
    if demo_mode || dir.as_os_str().is_empty() {
        return Ok(None);
    }
    std::env::home_dir()
        .map(|home| crate::shared_skills::bind_state_dir(&home, dir))
        .transpose()
}

/// Run the daemon with optional `--staging` mode and explicit `--port` override.
pub fn run_configured(
    dir: &Path,
    interval: Duration,
    args: RunOverrides,
) -> io::Result<RunOutcome> {
    let options = Options::for_run(dir, &args)?;
    let _skill_scope = bind_skill_state(dir, options.demo_mode)?;
    // Held for the whole run; the first sweep starts at once.
    let _home_sweep = std::env::home_dir()
        .filter(|_| !options.demo_mode)
        .map(|home| crate::t3_provider::sweep_periodically(home, crate::t3_provider::SWEEP_EVERY));
    let runner = if options.http.enabled && !options.demo_mode {
        options.delegate_runner.build_runner()?
    } else {
        None
    };
    run_loop(
        dir,
        interval,
        &SIGNAL,
        || {
            let mut poll = (!options.shared_state).then(|| crate::poll::Poll::new(dir, interval));
            move || match &mut poll {
                Some(primary) => Ok(primary.snapshot()),
                None => Ok(serde_json::from_slice(&read(
                    &dir.join("status.json"),
                    192 * 1024,
                )?)?),
            }
        },
        &options,
        runner,
        None,
    )
}

/// The poll returns a v1 status projection with its original snapshot_at. The single
/// writer owns heartbeat fields and retains the last snapshot through poll failures.
/// The loopback HTTP API stays off; see [`run_with_options`].
pub fn run_with_poll(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    poll: impl FnMut() -> io::Result<Value>,
) -> io::Result<RunOutcome> {
    run_with_options(dir, interval, stop, poll, &Options::default())
}

/// [`run_with_poll`] plus opt-in features. With `options.http.enabled`, the loop also
/// serves the bearer-authenticated loopback HTTP v1 API from the same status it
/// writes, and publishes its port as `http_port` in local-api.json. When
/// `options.delegate_runner.enabled` is also `true`, a live [`SubprocessAgentRunner`](crate::subprocess_runner::SubprocessAgentRunner) is
/// wired into `/v1/delegates`. Enabling either fails the run if the listener cannot bind
/// or the runner configuration is invalid; the API is never served without a token.
pub fn run_with_options(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    poll: impl FnMut() -> io::Result<Value>,
    options: &Options,
) -> io::Result<RunOutcome> {
    let runner = if options.http.enabled && !options.demo_mode {
        options.delegate_runner.build_runner()?
    } else {
        None
    };
    run_loop(dir, interval, stop, || poll, options, runner, None)
}

/// [`run_with_options`] with an explicit [`AgentRunner`] for `/v1/delegates` endpoints.
pub fn run_with_options_and_runner(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    poll: impl FnMut() -> io::Result<Value>,
    options: &Options,
    runner: Arc<dyn AgentRunner>,
) -> io::Result<RunOutcome> {
    run_loop(dir, interval, stop, || poll, options, Some(runner), None)
}

mod slot_refill_worker {
    //! The heartbeat is the sole producer. The admission permit covers both
    //! delivery and execution, so a busy tick cannot accumulate stale polls.
    use super::admission::{AdmissionGate, Permit, WorkKind};
    use serde_json::Value;
    use std::{io, sync::{Arc, mpsc}, thread};

    struct Poll {
        status: Arc<Value>,
        observed: Option<f64>,
        _permit: Permit,
    }

    pub(super) struct Worker {
        gate: AdmissionGate,
        sender: Option<mpsc::SyncSender<Poll>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl Worker {
        pub(super) fn start(
            gate: AdmissionGate,
            mut runtime: crate::slot_refill_publisher::live::SlotRefillRuntime,
            web: Option<crate::web_host_routes::WebHostConfig>,
            sessions: Option<std::sync::Arc<crate::runner::SessionService>>,
        ) -> io::Result<Self> {
            use crate::slot_refill_publisher::live;
            Self::spawn(gate, move |status, observed| {
                if let Err(e) = live::tick(
                    &mut runtime,
                    status,
                    observed,
                    || live::prompt_count(web.as_ref()),
                    sessions.as_deref(),
                    || crate::host::sample_memory().map(|m| m.used_percent),
                ) {
                    eprintln!("refill tick failed: {e}");
                }
            })
        }

        fn spawn(
            gate: AdmissionGate,
            mut tick: impl FnMut(&Arc<Value>, Option<f64>) + Send + 'static,
        ) -> io::Result<Self> {
            let (sender, receiver) = mpsc::sync_channel::<Poll>(1);
            let worker_gate = gate.clone();
            let handle = thread::Builder::new()
                .name("slot-refill".into())
                .spawn(move || {
                    for poll in receiver {
                        if worker_gate.allows_refill() {
                            tick(&poll.status, poll.observed);
                        }
                    }
                })?;
            Ok(Self {
                gate,
                sender: Some(sender),
                handle: Some(handle),
            })
        }

        pub(super) fn submit(&mut self, status: &Arc<Value>, observed: Option<f64>) -> io::Result<()> {
            if self.gate.held(WorkKind::Refill) == 0
                && let Ok(permit) = self.gate.try_enter(WorkKind::Refill)
            {
                let poll = Poll {
                    status: Arc::clone(status),
                    observed,
                    _permit: permit,
                };
                self.sender
                    .as_ref()
                    .expect("active worker")
                    .try_send(poll)
                    .map_err(|_| io::Error::other("refill worker unavailable"))?;
            }
            Ok(())
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            drop(self.sender.take());
            if let Some(handle) = self.handle.take()
                && handle.join().is_err()
            {
                eprintln!("refill worker panicked");
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Duration;

        #[test]
        fn refill_is_nonblocking_single_flight_and_joined_on_stop() {
            let gate = AdmissionGate::default();
            let (tx, rx) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            let mut worker = Worker::spawn(gate.clone(), move |status, at| {
                tx.send((Value::clone(status), at)).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
            })
            .unwrap();
            worker.submit(&Arc::new(Value::Bool(true)), Some(17.)).unwrap();
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                (Value::Bool(true), Some(17.))
            );
            worker.submit(&Arc::new(Value::Null), None).unwrap();
            assert_eq!(gate.held(WorkKind::Refill), 1);
            gate.close(Duration::ZERO);
            release.send(()).unwrap();
            drop(worker);
            assert_eq!(gate.held(WorkKind::Refill), 0);
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn draining_refuses_new_ticks() {
            let gate = AdmissionGate::default();
            gate.close(Duration::ZERO);
            let (tx, rx) = mpsc::channel();
            let mut worker = Worker::spawn(gate, move |_, _| tx.send(()).unwrap()).unwrap();
            worker.submit(&Arc::new(Value::Null), None).unwrap();
            drop(worker);
            assert!(rx.try_recv().is_err());
        }
    }
}

#[cfg(test)]
fn run_with_options_and_verifier(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    poll: impl FnMut() -> io::Result<Value>,
    options: &Options,
    verifier: Arc<dyn crate::worktrees::VerifyBackend>,
) -> io::Result<RunOutcome> {
    run_loop(dir, interval, stop, || poll, options, None, Some(verifier))
}
