//! Final steps of the daemon loop, shared by a stop and a restart.
#![forbid(unsafe_code)]

use super::{
    RunOutcome,
    admission::AdmissionGate,
    idle_census::Census,
    phone_pwa::PhonePwaWorker,
    restart::{RelaunchPlan, RestartControl},
};
use crate::{
    colab_keepwarm::ColabKeepWarmWorker, feature_requests::FeatureRequestDispatcherWorker,
    hook_timers::HookTimerWorker, http::LoopbackServer, rag_indexer::AutoSyncWorker,
    runner::SessionService, schedules::SchedulerWorker,
    service::{STOP_MARKER_FILE, relaunch, supervisor},
    storage::regular_exists_no_follow,
    web_host_routes::{AgySessions, durable_turn::Journal},
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

/// How long shutdown waits for the lease handoff. A renewal already under way has
/// to finish first (peer and witness calls, each bounded), and the drain, its
/// acknowledgment and the lost-reply recovery need up to three more peer calls.
const HANDOFF_BUDGET: Duration = Duration::from_secs(15);
/// How long a restart waits for its workers. The process then exits anyway, long before the
/// relaunch helper gives up.
const RESTART_JOIN_BUDGET: Duration = Duration::from_secs(20);
/// How long a restart then waits for detached threads to stop their children.
const DETACHED_BUDGET: Duration = Duration::from_secs(3);
const CANCEL_INTERVAL: Duration = Duration::from_millis(100);
const _: () = assert!(
    RESTART_JOIN_BUDGET.as_secs() + DETACHED_BUDGET.as_secs() + HANDOFF_BUDGET.as_secs()
        < relaunch::RELAUNCH_WAIT_S / 2
);

/// Background workers of the loop, stopped in field order.
pub(super) struct Workers {
    pub(super) colab_keepwarm: Option<ColabKeepWarmWorker>,
    pub(super) rag_auto_sync: Option<AutoSyncWorker>,
    pub(super) feature_requests: Option<FeatureRequestDispatcherWorker>,
    pub(super) hook_timers: Option<HookTimerWorker>,
    pub(super) scheduler: Option<SchedulerWorker>,
    pub(super) phone_pwa: Option<PhonePwaWorker>,
    pub(super) agy_sessions: AgySessions,
}

impl Workers {
    fn shutdown(self) {
        // Both can be busy with a run, so they stop together.
        if let Some(worker) = &self.hook_timers {
            worker.request_stop();
        }
        if let Some(worker) = &self.scheduler {
            worker.request_stop();
        }
        if let Some(mut worker) = self.colab_keepwarm {
            worker.shutdown();
        }
        if let Some(mut worker) = self.rag_auto_sync {
            worker.shutdown();
        }
        if let Some(mut worker) = self.feature_requests {
            worker.shutdown();
        }
        if let Some(mut worker) = self.hook_timers {
            worker.shutdown();
        }
        if let Some(mut worker) = self.scheduler {
            worker.shutdown();
        }
        if let Some(mut worker) = self.phone_pwa {
            worker.shutdown();
        }
        self.agy_sessions.shutdown();
    }
}

/// Decides whether this process can start its own replacement.
pub(super) fn restart_plan(
    options: &super::Options,
) -> Result<RelaunchPlan, &'static str> {
    if options.shared_state {
        return Err("shared_state");
    }
    options.relaunch.clone().ok_or("run_overrides")
}

/// One reading of the running work. Without HTTP nothing can accept a request, so every
/// count is known to be zero.
pub(super) fn census(
    restart: &RestartControl,
    http: Option<&Arc<LoopbackServer>>,
    sessions: Option<&Arc<SessionService>>,
    journal: Option<&Arc<Journal>>,
) -> Census {
    let mut census = Census::from_gate(restart.gate());
    (census.prompts, census.harness_runs, census.scripts) =
        http.map_or((Some(0), Some(0), Some(0)), |server| server.running_work());
    census.delegates = sessions.map_or(Some(0), |service| service.drain_delegate_count());
    census.journal_workers = journal.map_or(Some(0), |journal| journal.open_count());
    census
}

/// True once `--stop` or a signal asked for a plain exit. It overrides a restart.
pub(super) fn stop_requested(stop: &AtomicBool, dir: &Path) -> bool {
    stop.load(Ordering::Acquire)
        || regular_exists_no_follow(&dir.join(STOP_MARKER_FILE)).unwrap_or(false)
}

/// What the loop hands over when it ends.
pub(super) struct Exit<'a> {
    pub(super) dir: &'a Path,
    pub(super) stop: &'a AtomicBool,
    pub(super) restarting: bool,
    pub(super) gate: &'a AdmissionGate,
    pub(super) sessions: Option<&'a Arc<SessionService>>,
    pub(super) http: Option<&'a Arc<LoopbackServer>>,
    pub(super) handoff: Option<Arc<crate::workload_balancer::WorkloadBalancer>>,
}

/// Ends the run. `server.announce_shutdown` is the terminal event for clients, so it is
/// sent only here, once the process is certain to exit.
pub(super) fn finish<T: Send + 'static>(
    exit: Exit<'_>,
    // Join refill, then Coach, then the HTTP dispatch pool, in tuple drop order.
    serving: T,
    workers: Workers,
) -> RunOutcome {
    let _trial_stop = if !exit.restarting && exit.stop.load(Ordering::Acquire) {
        supervisor::announce_trial_stop(exit.dir)
    } else {
        None
    };
    if !exit.restarting {
        relaunch::withdraw(exit.dir);
    }
    // Closed before the serving pool drops, or a due schedule could still start
    // while the lease is renewed for work admitted earlier.
    exit.gate.close(Duration::ZERO);
    if let Some(server) = exit.http {
        server.announce_shutdown();
    }
    let work = move || {
        drop(serving);
        workers.shutdown();
    };
    // Keep renewing during joins, including when the serving pool is slow
    // to drop. Disconnect wakes the poller immediately before handoff.
    let (stop_polling, stopped) = mpsc::channel::<()>();
    thread::scope(|scope| {
        if let Some(balancer) = &exit.handoff {
            scope.spawn(move || {
                let interval = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(10) };
                loop {
                    balancer.poll_lease();
                    if stopped.recv_timeout(interval) != Err(RecvTimeoutError::Timeout) {
                        break;
                    }
                }
            });
        }
        let _stop_polling = stop_polling;
        if exit.restarting {
            let sessions = exit.sessions;
            let cancel = || {
                if let Some(sessions) = sessions {
                    sessions.cancel_all_running();
                }
            };
            let settled = || {
                exit.gate.held_work() == 0
                    && sessions.is_none_or(|sessions| sessions.drain_delegate_count() == Some(0))
                    && exit.http.is_none_or(|server| server.running_work().0 == Some(0))
            };
            interrupt_and_join(exit.gate, RESTART_JOIN_BUDGET, cancel, work);
            wait_until(DETACHED_BUDGET, settled);
        } else {
            work();
        }
    });
    // Keep the lease through the scheduler's final commit and retry flush.
    if let Some(done) = exit.handoff.and_then(|b| b.drain_lease())
        && done.recv_timeout(HANDOFF_BUDGET) == Err(RecvTimeoutError::Timeout)
    {
        eprintln!("fw-daemon: failover handoff timed out; the peer may have to wait for the lease to expire");
    }
    outcome(exit.restarting, exit.stop, exit.dir)
}

/// Decided last: a stop that arrived while the workers were ending cancels the restart.
fn outcome(restarting: bool, stop: &AtomicBool, dir: &Path) -> RunOutcome {
    if !restarting {
        return RunOutcome::Finished;
    }
    if stop_requested(stop, dir) {
        relaunch::withdraw(dir);
        return RunOutcome::Finished;
    }
    RunOutcome::RestartRequested
}

/// Interrupts all admitted work, then runs `work` (which joins the workers) for at most
/// `budget`. `cancel` is repeated because a worker can still start a child it had already
/// claimed. Returns false when `work` was left behind; the process exit ends it.
fn interrupt_and_join(
    gate: &AdmissionGate,
    budget: Duration,
    cancel: impl Fn(),
    work: impl FnOnce() + Send + 'static,
) -> bool {
    gate.interrupt();
    let until = Instant::now() + budget;
    let (done, finished) = mpsc::channel::<()>();
    let spawned = thread::Builder::new()
        .name("fw-restart-join".into())
        .spawn(move || {
            let _done = done;
            work();
        });
    if let Err(error) = spawned {
        eprintln!("fw-daemon: cannot join the workers before the restart: {error}");
        return false;
    }
    loop {
        cancel();
        match finished.recv_timeout(CANCEL_INTERVAL) {
            Err(RecvTimeoutError::Timeout) if Instant::now() < until => {}
            Err(RecvTimeoutError::Timeout) => {
                eprintln!("fw-daemon: restarting while a worker is still busy");
                return false;
            }
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return true,
        }
    }
}

fn wait_until(budget: Duration, ready: impl Fn() -> bool) {
    let until = Instant::now() + budget;
    while !ready() && Instant::now() < until {
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests;
