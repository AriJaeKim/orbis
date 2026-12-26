//! Starts a stored delegate: builds its completion sink, waits for its route, then launches.
use super::super::cancel_watch::CancelWatch;
use super::super::completion::truncate_at_char_boundary;
use super::super::outage_sink::{MayRun, OutageSink, Replay};
use super::super::structured::{Corrector, StructuredSink};
use super::super::{
    AgentRunner, CommandPlan, CompletionEvent, CompletionSink, DelegateWorktrees,
    ProvisionedWorktree, RunRequest, RunnerError, RunnerPermit, ServiceError,
};
use super::dispatch::{LaunchReservation, authorized_mode};
use super::{CoordinatedSink, SessionService};
use crate::dispatch_eval::EffortLevel;
use crate::provider_outage::route_key;
use crate::threads::structured_output::{StructuredRecord, StructuredView};
use crate::threads::{DelegateRun, DelegateState, MAX_SUMMARY_BYTES};
use chrono::{DateTime, Utc};
use fw_core::output_schema::OutputSchema;
use std::sync::Arc;
use std::time::{Duration, Instant};

type Launched = (DelegateRun, CommandPlan, Option<ProvisionedWorktree>);

/// A delegate that is on disk with its slot reserved.
pub(super) struct Prepared {
    pub(super) runner: Arc<dyn AgentRunner>,
    pub(super) created: DelegateRun,
    pub(super) request: RunRequest,
    pub(super) plan: CommandPlan,
    pub(super) effort: Option<EffortLevel>,
    pub(super) schema: Option<OutputSchema>,
    pub(super) permit: RunnerPermit,
    pub(super) provisioned: Option<ProvisionedWorktree>,
}

/// Everything a launch needs once the caller has returned.
struct Launch {
    sink: Arc<CoordinatedSink>,
    run_sink: Arc<dyn CompletionSink>,
    runner: Arc<dyn AgentRunner>,
    worktrees: Option<Arc<dyn DelegateWorktrees>>,
    created: DelegateRun,
    request: RunRequest,
    plan: CommandPlan,
    permit: RunnerPermit,
    provisioned: Option<ProvisionedWorktree>,
}

impl Launch {
    /// `reserve` is permanent, so the runner calls it after its last own check.
    fn start(self, now: DateTime<Utc>, reserve: Option<LaunchReservation<'_>>) -> Result<Launched, ServiceError> {
        let Self { sink, run_sink, runner, worktrees, created, request, plan, permit, provisioned } = self;
        let mut refused = None;
        let started = match reserve {
            None => runner.start_reserved(&request, &plan, run_sink, permit),
            Some(reserve) => runner.start_committed(&request, &plan, run_sink, permit, &mut || {
                reserve().map_err(|e| {
                    let shown = RunnerError::ExecutionFailed(e.to_string());
                    refused = Some(e);
                    shown
                })
            }),
        };
        let handle = match started {
            Ok(handle) => handle,
            Err(err) => {
                release_worktree(worktrees.as_ref(), provisioned.as_ref());
                sink.launch_failed(&created, &err.to_string(), now);
                return Err(refused.unwrap_or(ServiceError::Runner(err)));
            }
        };
        let final_run = {
            let store = sink
                .store
                .lock()
                .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
            let current = store.get_delegate(&created.id)?;
            if current.state == DelegateState::Starting && handle.state != DelegateState::Starting {
                store.transition_delegate(&created.id, handle.state, handle.summary.clone(), now)?
            } else {
                current
            }
        };
        if final_run.state.is_terminal() {
            sink.emit(super::delivery::from_run(&final_run));
        }
        Ok((final_run, plan, provisioned))
    }

    /// Returns the delegate as `starting` and launches it after `wait`. It keeps its slot
    /// meanwhile, so a full runner refuses new work instead of queueing it here.
    fn start_after(self, wait: Duration, watch: CancelWatch, now: DateTime<Utc>, pending_write: Option<Arc<()>>) -> Result<Launched, ServiceError> {
        let id = self.created.id.clone();
        // A cancel that is already recorded stops the launch itself.
        let Ok(flag) = watch.begin(&id) else {
            return self.start(now, None);
        };
        let answer = (self.created.clone(), self.plan.clone(), self.provisioned.clone());
        let (sink, worktrees) = (self.sink.clone(), self.worktrees.clone());
        let ending = watch.clone();
        let due = Instant::now() + wait;
        let parent = fw_core::trace_context::current();
        let waiter = std::thread::Builder::new().name("delegate-prefix-wait".into()).spawn(move || {
            let _trace = fw_core::trace_context::WorkerContext::enter(parent);
            let _slot = pending_write;
            watch.wait_while(&flag, || Instant::now() < due);
            let ours = watch.end(&self.created.id);
            let stopping = watch.stopping();
            if ours && !stopping {
                // A failure is stored and delivered to the parent by `start`.
                let _ = self.start(Utc::now(), None);
                return;
            }
            release_worktree(self.worktrees.as_ref(), self.provisioned.as_ref());
            // A cancel reports its own ending.
            if ours {
                self.sink.launch_failed(&self.created, "daemon_stopping", Utc::now());
            }
        });
        if waiter.is_err() {
            ending.end(&id);
            release_worktree(worktrees.as_ref(), answer.2.as_ref());
            sink.launch_failed(&answer.0, "delegate_worker_unavailable", now);
            return Err(ServiceError::Unavailable("delegate_worker_unavailable"));
        }
        Ok(answer)
    }
}

fn release_worktree(worktrees: Option<&Arc<dyn DelegateWorktrees>>, worktree: Option<&ProvisionedWorktree>) {
    if let (Some(provisioner), Some(worktree)) = (worktrees, worktree) {
        let _ = provisioner.release(&worktree.id);
    }
}

impl SessionService {
    pub(crate) fn check_delegate_transport(&self, provider: &str) -> Result<(), ServiceError> {
        let runner = self.runner.as_ref().ok_or(ServiceError::RunnerUnconfigured)?;
        if let Ok(cli) = super::super::AgentProvider::parse(provider)
            && cli != super::super::AgentProvider::Bonsai
            && !runner.supports_program(cli.as_str())
        {
            return Err(ServiceError::Unavailable("delegate_program_disabled"));
        }
        Ok(())
    }

    /// Only a launch from this daemon's own backlog brings a reservation.
    pub(super) fn launch_prepared(
        &self, prepared: Prepared, reserve: Option<LaunchReservation<'_>>, now: DateTime<Utc>,
    ) -> Result<Launched, ServiceError> {
        let Prepared { runner, created, request, plan, effort, schema, permit, provisioned } = prepared;
        let refilled = reserve.is_some();
        let sink = self.launch_sink(refilled);
        let may_run: MayRun = {
            let sink = sink.clone();
            Arc::new(move |request: &RunRequest| sink.may_run(request))
        };
        let corrector = Corrector {
            runner: runner.clone(), request: request.clone(), effort, may_run: may_run.clone(),
        };
        let mut run_sink = match self.structured_sink(sink.clone(), &created.id, schema, Some(corrector)) {
            Ok(run_sink) => run_sink,
            Err(e) => {
                release_worktree(self.worktrees.as_ref(), provisioned.as_ref());
                self.emit_launch_failure(&created, "output_schema_store_failed", now);
                return Err(e);
            }
        };
        let watch = CancelWatch::new(self.store.clone(), self.loopback_cancels.clone(), self.admission.clone());
        // The backlog tracks one worker process for each refill and has its own retries.
        if let Some(outages) = self.outages.clone().filter(|_| !refilled) {
            let replay = Replay { runner: runner.clone(), request: request.clone(), plan: plan.clone(), may_run };
            run_sink = Arc::new(OutageSink::new(run_sink, watch.clone(), outages, replay));
        }
        let wait = self.prefix_gate.claim(
            &route_key(request.provider.as_str(), &request.model),
            self.prefix_stagger(runner.as_ref()),
            Instant::now(),
        );
        let launch = Launch {
            sink, run_sink, runner, worktrees: self.worktrees.clone(),
            created, request, plan, permit, provisioned,
        };
        // A refill holds a lease that a wait could outlive. It still delays what follows it.
        if wait.is_zero() || refilled {
            launch.start(now, reserve)
        } else {
            let pending = (launch.request.permission_mode != crate::runner::PermissionMode::ReadOnly)
                .then(|| self.pending_writes.clone());
            launch.start_after(wait, watch, now, pending)
        }
    }

    /// The saved setting wins over the config file. Unreadable settings leave the gate as configured.
    pub(in crate::runner) fn prefix_stagger(&self, runner: &dyn AgentRunner) -> Duration {
        let saved = self.read_store().ok()
            .and_then(|store| crate::toggles::ToggleStore::new(store.state_dir()).load().ok())
            .and_then(|state| state.engine_settings)
            .and_then(|engine| engine.prefix_stagger_ms);
        // The settings file can be edited by hand, so the limit is applied here as well.
        let stagger = saved.map_or_else(|| runner.prefix_stagger_ms(), u64::from);
        Duration::from_millis(stagger.min(crate::runner::MAX_PREFIX_STAGGER_MS))
    }

    /// Schema state for a delegate that asked for one. None for every other delegate.
    pub(crate) fn structured_output(&self, run: &DelegateRun) -> Option<StructuredView> {
        self.read_store().ok()?.structured_view(&run.id, run.state)
    }

    /// Without a schema this is the plain sink, and nothing is written.
    pub(super) fn structured_sink(
        &self,
        sink: Arc<dyn CompletionSink>,
        id: &str,
        schema: Option<OutputSchema>,
        corrector: Option<Corrector>,
    ) -> Result<Arc<dyn CompletionSink>, ServiceError> {
        let Some(schema) = schema else {
            return Ok(sink);
        };
        self.read_store()?.write_structured(id, &StructuredRecord::pending(&schema))?;
        let watch = CancelWatch::new(self.store.clone(), self.loopback_cancels.clone(), self.admission.clone());
        Ok(Arc::new(StructuredSink::new(sink, self.store.clone(), watch, schema, corrector)))
    }

    pub(super) fn emit_launch_failure(&self, created: &DelegateRun, err: &str, now: DateTime<Utc>) {
        self.coordinated_sink().launch_failed(created, err, now);
    }
}

impl CoordinatedSink {
    /// Whether the parent's ceiling and the managed policy still allow this mode.
    fn may_run(&self, request: &RunRequest) -> bool {
        let Ok(store) = self.store.lock().map(|store| store.clone()) else {
            return false;
        };
        let parent = &request.parent_thread_id;
        let Ok((_guard, ceiling)) = store.locked_permission_ceiling(parent) else {
            return false;
        };
        let mode = request.permission_mode;
        authorized_mode(&self.managed_policy_path, parent, Some(mode), Some(request.provider.as_str()), ceiling)
            .is_ok_and(|allowed| allowed == mode)
    }

    fn launch_failed(&self, created: &DelegateRun, err: &str, now: DateTime<Utc>) {
        // Cancellation owns the terminal event even if it raced runner registration.
        if self.cancel_reasons.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&created.id)
        {
            return;
        }
        let summary = truncate_at_char_boundary(err, MAX_SUMMARY_BYTES).0.to_owned();
        if let Ok(store) = self.store.lock()
            && let Err(error) = store.fail_delegate_start(&created.id, &summary, now)
        {
            eprintln!("could not record delegate launch rejection: {error}");
        }
        self.emit(CompletionEvent {
            run_id: created.id.clone(),
            parent_thread_id: created.parent_thread_id.clone(),
            provider: created.provider.clone(),
            model: created.model.clone(),
            state: DelegateState::Failed,
            summary: Some(summary),
            emitted_at: now.to_rfc3339(),
            survivors: None,
        });
    }
}
