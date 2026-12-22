//! Final steps of the daemon loop, shared by a stop and a restart.
#![forbid(unsafe_code)]

use super::{
    RunOutcome,
    idle_census::Census,
    phone_pwa::PhonePwaWorker,
    restart::{RelaunchPlan, RestartControl},
};
use crate::{
    colab_keepwarm::ColabKeepWarmWorker, feature_requests::FeatureRequestDispatcherWorker,
    hook_timers::HookTimerWorker, http::LoopbackServer, rag_indexer::AutoSyncWorker,
    runner::SessionService, schedules::SchedulerWorker,
    web_host_routes::durable_turn::Journal,
};
use std::{
    path::Path,
    sync::{Arc, mpsc::Receiver},
    time::{Duration, Instant},
};

// Overlaps the one-second peer RPC with worker shutdown.
const HANDOFF_BUDGET: Duration = Duration::from_millis(1500);

/// Background workers of the loop, stopped in field order.
pub(super) struct Workers {
    pub(super) colab_keepwarm: Option<ColabKeepWarmWorker>,
    pub(super) rag_auto_sync: Option<AutoSyncWorker>,
    pub(super) feature_requests: Option<FeatureRequestDispatcherWorker>,
    pub(super) hook_timers: Option<HookTimerWorker>,
    pub(super) scheduler: Option<SchedulerWorker>,
    pub(super) phone_pwa: Option<PhonePwaWorker>,
}

impl Workers {
    fn shutdown(self) {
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

/// Ends the run. `server.announce_shutdown` is the terminal event for clients, so it is
/// sent only here, once the process is certain to exit.
pub(super) fn finish<T>(
    dir: &Path,
    restarting: bool,
    handoff: Option<Receiver<()>>,
    http: Option<&Arc<LoopbackServer>>,
    // The coach worker, then the HTTP dispatch pool; tuples drop in that order.
    serving: T,
    workers: Workers,
) -> RunOutcome {
    let deadline = Instant::now() + HANDOFF_BUDGET;
    if !restarting {
        crate::service::relaunch::withdraw(dir);
    }
    if let Some(server) = http {
        server.announce_shutdown();
    }
    drop(serving);
    workers.shutdown();
    if let Some(done) = handoff {
        let _ = done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
    if restarting {
        RunOutcome::RestartRequested
    } else {
        RunOutcome::Finished
    }
}
