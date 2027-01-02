//! Starts a fresh child when a delegated child stops at its context checkpoint.
//!
//! A tracked child that replies `CONTINUE` with a verified checkpoint ends as
//! `continued`, and a new run takes over in the same worktree with the original task and
//! the checkpoint. Its completion reaches the parent only after the new run exists, so the
//! parent is never told to wait for a run that did not start. Every other end of the chain
//! carries a stable `terminal_reason`.

use super::super::completion::truncate_at_char_boundary;
use super::*;
use crate::dispatch_eval::EffortLevel;
use crate::runner::{AgentProvider, CommandPlan, RunRequest};
use crate::subprocess_runner::carry_survivor_note;
use crate::threads::{MAX_SUMMARY_BYTES, StoreError};
use fw_contract::work::DelegateCheckpoint;
use fw_core::child_checkpoint::{
    CHECKPOINT_CADENCE_TOKENS_ENV, CHECKPOINT_DIR_ENV, CHECKPOINT_SEQUENCE_ENV,
    CHECKPOINT_TOKENS_ENV, CONTINUE_OUTCOME, CheckpointError, CheckpointReason, ChildCheckpoint,
    MAX_CHILD_CHECKPOINT_RELAUNCHES, reports_continue, young_daly_cadence_for_threshold,
};
use std::collections::hash_map::Entry;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Condvar, OnceLock, Weak};
use std::time::{Duration, Instant};

mod files;
mod preempt;
mod relaunch;

use files::{checkpoint_dir, without_path};
pub(super) use files::retire;

/// How long a fresh child may wait for a free runner slot or quota gate.
const RELAUNCH_CAPACITY_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 120 });
const RELAUNCH_POLL: Duration = Duration::from_millis(if cfg!(test) { 25 } else { 100 });
/// Part of the finished child's own report repeated to the fresh child.
const MAX_HANDOVER_REPORT_BYTES: usize = 4 * 1024;
/// Earlier checkpoints a fresh child is given, newest kept.
const MAX_TRAIL_ENTRIES: usize = MAX_CHILD_CHECKPOINT_RELAUNCHES as usize + 1;
const SURVIVOR_NOTE_MARK: &str = "; cleanup: ";

const CAP_REACHED: &str = "checkpoint_relaunch_cap_reached";
const RELAUNCH_FAILED: &str = "checkpoint_relaunch_failed";
const RELAUNCH_AT_CAPACITY: &str = "checkpoint_relaunch_at_capacity";
const RELAUNCH_INTERRUPTED: &str = "checkpoint_relaunch_interrupted";
const RELAUNCH_QUOTA_HELD: &str = "relaunch_quota_held";
const SURVIVORS_PRESENT: &str = "survivors_present";

/// What a fresh child needs from the run it replaces. The prompt can hold private task
/// text, so it stays in memory and a daemon restart ends the chain.
#[derive(Clone)]
struct Launch {
    prompt: String,
    effort: Option<EffortLevel>,
    permission_mode: PermissionMode,
    /// Rendered checkpoints of every earlier run in this chain, oldest first.
    trail: Vec<String>,
    /// Context threshold exported to this child, in tokens.
    threshold_tokens: u64,
    /// Young-Daly proactive checkpoint cadence exported to this child, in tokens.
    cadence_tokens: u64,
    /// Most recent checkpoint token count observed in this child's own context window.
    last_checkpoint_tokens: Option<u64>,
    /// Latest context token count observed from live output for this child.
    observed_tokens: u64,
    /// The runner accepted this child. A successor still waiting to relaunch has no run to
    /// preempt.
    active: bool,
    /// Why the previous child was replaced: `PreemptYield` only when the daemon preempted it,
    /// whatever reason the on-disk checkpoint carries.
    last_reason: CheckpointReason,
    /// Explicit scheduling priority of this active run (higher = more urgent).
    /// `None` until explicitly configured via `set_run_preemption_context` or priority dispatch.
    priority: Option<i32>,
    /// Estimated remaining wall-clock seconds, used by the 90s Gittins preemption shield.
    estimated_remaining_secs: Option<u64>,
    /// Estimate from the latest hook checkpoint, for a child that prints no usage while it runs.
    checkpoint_remaining_secs: Option<u64>,
    /// Monotonic timestamp when this child run started, used to estimate burn rate.
    started_at: Instant,
    /// A preemption-yield checkpoint write is currently in flight for this run.
    yielding: bool,
    /// A daemon `PreemptYield` checkpoint was written so preemption cancel can hand over.
    preempt_yielded: bool,
    /// Highest checkpoint sequence allocated for this run by daemon preemption writes.
    allocated_sequence: u32,
    /// Per-run lock serializing checkpoint writes and sequence allocation.
    write_lock: Arc<Mutex<()>>,
    /// The run ended and its replacement is being started.
    handing_over: bool,
}

/// Tracked children. Untracked runs keep a `CONTINUE` reply as an ordinary completion.
#[derive(Default)]
pub(super) struct Checkpoints {
    service: OnceLock<Weak<SessionService>>,
    launches: Mutex<HashMap<String, Launch>>,
    /// Active preemptors holding slot priority over a yielded victim's relaunch.
    preempt_holds: Mutex<HashMap<String, usize>>,
    preempt_cvar: Condvar,
    /// Runs in the middle of a handover, right before its outcome is stored.
    #[cfg(test)]
    pub(super) before_settle: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Checkpoints {
    fn launches(&self) -> std::sync::MutexGuard<'_, HashMap<String, Launch>> {
        self.launches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn service_ref(&self) -> Option<Arc<SessionService>> {
        self.service.get().and_then(Weak::upgrade)
    }

    pub(super) fn is_tracked(&self, id: &str) -> bool {
        self.launches().contains_key(id)
    }

    pub(super) fn has_active_handover(&self) -> bool {
        self.launches().values().any(|launch| launch.handing_over)
    }

    /// Whether a tracked run is being handed over. `None` for a run that is not tracked.
    pub(super) fn is_handing_over(&self, id: &str) -> Option<bool> {
        self.launches().get(id).map(|launch| launch.handing_over)
    }

    /// Tracks a run when it reports `CONTINUE` or exits from a daemon `PreemptYield`,
    /// marking it as being handed over. Serializes with any in-flight preemption write.
    /// `None` leaves the completion alone; `Some(None)` means a handover already owns it.
    fn claim(&self, event: &CompletionEvent) -> Option<Option<Launch>> {
        loop {
            let inflight_write = {
                let mut launches = self.launches();
                let launch = launches.get_mut(&event.run_id)?;
                if launch.yielding {
                    Some(Arc::clone(&launch.write_lock))
                } else if launch.handing_over {
                    return Some(None);
                } else {
                    let continue_handover = event.state == DelegateState::Completed
                        && event.summary.as_deref().is_some_and(reports_continue);
                    let preempt_handover =
                        event.state == DelegateState::Cancelled && launch.preempt_yielded;
                    if continue_handover || preempt_handover {
                        launch.handing_over = true;
                        return Some(Some(launch.clone()));
                    }
                    launches.remove(&event.run_id);
                    return None;
                }
            };
            if let Some(lock) = inflight_write {
                // Wait for the in-flight preemption write to complete without holding `launches`.
                let _guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }
}

/// A chain that ended without finishing its task.
struct Stop {
    state: DelegateState,
    reason: &'static str,
    detail: String,
}

impl Stop {
    fn blocked(reason: &'static str, detail: String) -> Self {
        Self {
            state: DelegateState::Blocked,
            reason,
            detail,
        }
    }

    fn cancelled(reason: String) -> Self {
        Self {
            state: DelegateState::Cancelled,
            reason: "",
            detail: reason,
        }
    }
}

impl SessionService {
    /// Shares the service and lets it start fresh children from checkpoints.
    pub(crate) fn into_shared(self) -> Arc<Self> {
        let service = Arc::new(self);
        let _ = service.checkpoints.service.set(Arc::downgrade(&service));
        service
    }

    /// The threshold and directory for a run that can be tracked.
    fn checkpoint_settings(&self, request: &RunRequest) -> Option<(u64, std::path::PathBuf)> {
        let tokens = self.runner.as_ref().and_then(|r| r.child_checkpoint_tokens())?;
        if self.checkpoints.service.get().is_none()
            || !matches!(
                request.provider,
                AgentProvider::Claude | AgentProvider::Codex
            )
            || request.run_id.starts_with("sched-")
            || request.parent_thread_id.starts_with("peer_")
        {
            return None;
        }
        let dir = self.store.lock().ok().and_then(|s| checkpoint_dir(&s))?;
        Some((tokens, dir))
    }

    /// Exports the checkpoint settings to an eligible child and remembers how to replace it.
    ///
    /// Peer-owned runs belong to another daemon, and only Claude and Codex have the hook
    /// event that writes checkpoints. Refill runs never get here and scheduled runs have
    /// their own reply contract.
    pub(super) fn track_checkpoints(
        &self,
        request: &RunRequest,
        effort: Option<EffortLevel>,
        checkpoint: Option<&DelegateCheckpoint>,
        plan: &mut CommandPlan,
    ) {
        let Some((tokens, dir)) = self.checkpoint_settings(request) else {
            // A successor is tracked before it launches. One that launches untracked must
            // not keep that entry, or its completion would be taken for a handover.
            self.checkpoints.launches().remove(&request.run_id);
            return;
        };
        let sequence = checkpoint.and_then(|c| c.checkpoint_sequence).unwrap_or(0);
        let cadence = young_daly_cadence_for_threshold(tokens);
        for (key, value) in [
            (CHECKPOINT_DIR_ENV, dir.to_string_lossy().into_owned()),
            (CHECKPOINT_TOKENS_ENV, tokens.to_string()),
            (CHECKPOINT_CADENCE_TOKENS_ENV, cadence.to_string()),
            (CHECKPOINT_SEQUENCE_ENV, sequence.to_string()),
        ] {
            plan.env.insert(key.into(), value);
        }
        // Keep multi-hop permissions monotonically non-escalating if a parent ceiling clamped them.
        match self.checkpoints.launches().entry(request.run_id.clone()) {
            Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                existing.permission_mode = existing.permission_mode.min(request.permission_mode);
                existing.threshold_tokens = tokens;
                existing.cadence_tokens = cadence;
                existing.last_checkpoint_tokens = None;
                existing.observed_tokens = 0;
                existing.active = false;
                existing.checkpoint_remaining_secs = None;
                existing.started_at = Instant::now();
            }
            Entry::Vacant(entry) => {
                entry.insert(Launch {
                    prompt: request.prompt.clone(),
                    effort,
                    permission_mode: request.permission_mode,
                    trail: Vec::new(),
                    threshold_tokens: tokens,
                    cadence_tokens: cadence,
                    last_checkpoint_tokens: None,
                    observed_tokens: 0,
                    active: false,
                    last_reason: CheckpointReason::ContextThreshold,
                    priority: None,
                    estimated_remaining_secs: None,
                    checkpoint_remaining_secs: None,
                    started_at: Instant::now(),
                    yielding: false,
                    preempt_yielded: false,
                    allocated_sequence: 0,
                    write_lock: Arc::new(Mutex::new(())),
                    handing_over: false,
                });
            }
        }
    }
}

impl CoordinatedSink {
    /// Takes over the completion of a tracked child that stopped at a checkpoint.
    /// Returns `true` when a relaunch now owns its delivery.
    pub(super) fn hand_over(&self, event: &mut CompletionEvent) -> bool {
        let launch = match self.checkpoints.claim(event) {
            None => return false,
            Some(None) => return true,
            Some(Some(launch)) => launch,
        };
        let started = self.begin_relaunch(event, launch);
        if !started {
            self.checkpoints.launches().remove(&event.run_id);
        }
        started
    }

    fn begin_relaunch(&self, event: &mut CompletionEvent, mut launch: Launch) -> bool {
        let store = match self.store.lock() {
            Ok(store) => store.clone(),
            Err(_) => {
                return self.refuse(None, None, event, "the run store is unavailable".into());
            }
        };
        let run = match store.get_delegate(&event.run_id) {
            Ok(run) => run,
            Err(err) => return self.refuse(Some(&store), None, event, err.to_string()),
        };
        match self.requested_cancel(&store, &run.id) {
            Ok(Some(reason)) => {
                event.state = DelegateState::Cancelled;
                event.summary = Some(carry_survivor_note(&reason, event.summary.as_deref()));
                // Stored before the claim ends, so the cancel that waits on it sees the result.
                let view = run.checkpoint.unwrap_or_default();
                let summary = event.summary.clone().unwrap_or_default();
                if let Err(err) = self.settle(&store, &run.id, event.state, summary, view) {
                    eprintln!("cancel of {} not recorded yet: {err}", run.id);
                }
                return false;
            }
            Ok(None) => {}
            Err(err) => {
                return self.refuse(Some(&store), run.checkpoint.clone(), event, err.to_string());
            }
        }
        let mut view = run.checkpoint.clone().unwrap_or_default();
        view.latest_checkpoint_path = None;
        let base = view.checkpoint_sequence.unwrap_or(0);
        let loaded = checkpoint_dir(&store)
            .ok_or(CheckpointError::Missing)
            .and_then(|dir| {
                let checkpoint = ChildCheckpoint::load(&dir, &run.id)?;
                if checkpoint.sequence <= base {
                    return Err(CheckpointError::Corrupt("sequence"));
                }
                Ok((
                    checkpoint.outcome(&dir.join(format!("{}.json", run.id))),
                    checkpoint,
                ))
            });
        if let Ok((outcome, _)) = &loaded {
            view.latest_checkpoint_path = Some(outcome.checkpoint_path.clone());
            view.checkpoint_sequence = Some(outcome.sequence);
            view.checkpoint_tokens = Some(outcome.tokens);
        }
        if let Some(survivors) = event.survivors
            && survivors != fw_meters::Survivors::None
        {
            let detail = survivors
                .note()
                .unwrap_or_else(|| "child process cleanup incomplete".into());
            let stop = Stop::blocked(SURVIVORS_PRESENT, detail);
            self.stop_chain(&store, event, view, &stop);
            return false;
        }
        let (outcome, checkpoint) = match loaded {
            Ok(loaded) => loaded,
            Err(err) => {
                let stop = Stop {
                    state: DelegateState::Failed,
                    reason: err.code(),
                    detail: err.to_string(),
                };
                self.stop_chain(&store, event, view, &stop);
                return false;
            }
        };
        // Only a daemon preemption is an involuntary slot yield that skips the relaunch cap.
        // A hook's cadence checkpoint is also marked `PreemptYield`, so the file cannot say.
        let preempted = launch.preempt_yielded;
        if !preempted && view.relaunch_count >= MAX_CHILD_CHECKPOINT_RELAUNCHES {
            let stop = Stop::blocked(
                CAP_REACHED,
                format!("{MAX_CHILD_CHECKPOINT_RELAUNCHES} fresh children already ran"),
            );
            self.stop_chain(&store, event, view, &stop);
            return false;
        }
        let service = self.checkpoints.service.get().cloned().unwrap_or_default();
        let next = match crate::threads::generate_id("del") {
            Ok(next) => next,
            Err(err) => return self.refuse(Some(&store), Some(view), event, err.to_string()),
        };
        // Acquire handover ownership synchronously BEFORE persisting `Continued` or spawning.
        let handover_lock = match store
            .delegate_handover_path(&run.id)
            .and_then(|path| crate::storage::lock(&path).map_err(StoreError::Io))
        {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                return self.refuse(
                    Some(&store),
                    Some(view),
                    event,
                    "handover lock already held".into(),
                );
            }
            Err(err) => return self.refuse(Some(&store), Some(view), event, err.to_string()),
        };
        let workspace_lease = run.worktree.as_deref().map(|wt| {
            crate::workspace_lease::GLOBAL_COORDINATOR.reserve(
                Path::new(wt),
                crate::workspace_lease::ReservationKind::Delegate,
            )
        });
        view.relaunched_as = Some(next.clone());
        // The summary and the prompt outlive the file, so only `latest_checkpoint_path` names it.
        let raw = event.summary.clone().unwrap_or_default();
        let report = without_path(strip_survivor_note(&raw), &run.id, &outcome.checkpoint_path);
        let reason = if preempted {
            CheckpointReason::PreemptYield
        } else {
            CheckpointReason::ContextThreshold
        };
        let reason_tag = if reason.is_default() {
            String::new()
        } else {
            format!(" ({reason})")
        };
        let summary = format!(
            "{CONTINUE_OUTCOME}: checkpoint {} written at {} tokens{reason_tag}. Fresh child {next} carries the task on.\n\n{report}",
            outcome.sequence, outcome.tokens,
        );
        let summary = bounded_summary(carry_survivor_note(&summary, Some(&raw)));
        // Persist first. The run then counts as ended, which frees its stream slot.
        let continued =
            match self.settle(&store, &run.id, DelegateState::Continued, summary, view.clone()) {
                Ok(run) if run.state == DelegateState::Continued => run,
                Ok(cancelled) => {
                    event.state = cancelled.state;
                    event.summary = cancelled.summary;
                    return false;
                }
                Err(err) => return self.refuse(Some(&store), Some(view), event, err.to_string()),
            };
        launch.trail.push(format!(
            "Checkpoint {}:\n{}",
            outcome.sequence,
            without_path(&checkpoint.render(), &run.id, &outcome.checkpoint_path)
        ));
        // Preemptions are not capped, so the chain's history has to be.
        let excess = launch.trail.len().saturating_sub(MAX_TRAIL_ENTRIES);
        launch.trail.drain(..excess);
        launch.last_reason = reason;
        // A fresh successor starts in an empty context window, so its Young-Daly cadence
        // resets to 0 instead of inheriting its predecessor's token watermark.
        launch.last_checkpoint_tokens = None;
        launch.observed_tokens = 0;
        launch.active = false;
        launch.estimated_remaining_secs = None;
        launch.checkpoint_remaining_secs = None;
        launch.started_at = Instant::now();
        launch.yielding = false;
        launch.preempt_yielded = false;
        launch.allocated_sequence = 0;
        launch.write_lock = Arc::new(Mutex::new(()));
        launch.handing_over = false;
        self.checkpoints
            .launches()
            .insert(next.clone(), launch.clone());
        let sink = service.upgrade().map(|service| service.coordinated_sink());
        let spawned = sink.is_some_and(|sink| {
            let continued = continued.clone();
            let next = next.clone();
            thread::Builder::new()
                .name("fw-child-relaunch".into())
                .spawn(move || {
                    let _handover_lock = handover_lock;
                    let run = DelegateRun {
                        summary: Some(report),
                        ..continued
                    };
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        SessionService::relaunch(&service, &run, &launch, &next, &_handover_lock)
                    }));
                    drop(workspace_lease);
                    let stop = result.unwrap_or_else(|_| {
                        sink.fail_unowned(&next);
                        Err(Stop::blocked(RELAUNCH_FAILED, "the relaunch panicked".into()))
                    });
                    sink.finish_handover(&run.id, &next, stop.err());
                })
                .is_ok()
        });
        if !spawned {
            self.finish_handover(
                &continued.id,
                &next,
                Some(Stop::blocked(
                    RELAUNCH_FAILED,
                    "no thread for the relaunch".into(),
                )),
            );
        }
        true
    }

    /// Delivers the finished child's completion once its replacement started or failed to.
    fn finish_handover(&self, id: &str, next: &str, stop: Option<Stop>) {
        let result = self
            .store
            .lock()
            .map_err(|_| StoreError::Corrupt("store poisoned".into()))
            .and_then(|store| {
                let run = store.get_delegate(id)?;
                // A replacement that exists reports for itself, however the launch ended.
                let replaced = match store.get_delegate(next) {
                    Ok(_) => true,
                    Err(StoreError::NotFound(_)) => false,
                    Err(err) => return Err(err),
                };
                Ok(match stop {
                    Some(stop) if run.state == DelegateState::Continued && !replaced => {
                        if stop.state == DelegateState::Cancelled {
                            cancel_continued_run(&store, run, &stop.detail, Utc::now())?
                        } else {
                            block_run(&store, run, &stop)?
                        }
                    }
                    _ => run,
                })
            });
        {
            let mut launches = self.checkpoints.launches();
            launches.remove(id);
            // An unstarted replacement never emits the event that would drop its entry.
            if result
                .as_ref()
                .is_ok_and(|run| run.state != DelegateState::Continued)
            {
                launches.remove(next);
            }
        }
        if let Err(err) = result.and_then(|run| self.attempt(delivery::from_run(&run), None)) {
            self.request_retry();
            eprintln!("completion pending retry: {err}");
        }
    }

    /// Fails a replacement whose launch panicked before any process owned it. Its live lease
    /// is held from the launch on, so a run that did start is left to its monitor.
    fn fail_unowned(&self, id: &str) {
        let unowned = self.store.lock().ok().and_then(|store| {
            let run = store.get_delegate(id).ok()?;
            let lease = crate::storage::lock(&store.delegate_live_path(id).ok()?).ok()??;
            (!run.state.is_terminal()).then_some((run, lease))
        });
        if let Some((run, _lease)) = unowned {
            self.emit(CompletionEvent {
                state: DelegateState::Failed,
                summary: Some("the relaunch panicked".into()),
                emitted_at: Utc::now().to_rfc3339(),
                ..delivery::from_run(&run)
            });
        }
    }

    /// Decides what recovery may do with an undelivered run. `Ok(None)` leaves it to the
    /// owner still starting its replacement; `Err` schedules a retry on transient errors.
    pub(super) fn recoverable(&self, run: DelegateRun) -> Result<Option<DelegateRun>, StoreError> {
        let next = run
            .checkpoint
            .as_ref()
            .and_then(|c| c.relaunched_as.as_deref());
        let (DelegateState::Continued, Some(next)) = (run.state, next) else {
            return Ok(Some(run));
        };
        if self.checkpoints.launches().contains_key(&run.id) {
            return Ok(None);
        }
        let store = self
            .store
            .lock()
            .map_err(|_| StoreError::Corrupt("store poisoned".into()))?;
        match store.get_delegate(next) {
            Ok(_) => return Ok(Some(run)),
            Err(StoreError::NotFound(_)) => {}
            Err(err) => return Err(err),
        }
        let Some(_handover) = crate::storage::lock(&store.delegate_handover_path(&run.id)?)?
        else {
            return Ok(None);
        };
        let Some(_owner) = crate::storage::lock(&store.delegate_live_path(&run.id)?)? else {
            return Ok(None);
        };
        // The owner may have finished between the first read and the locks.
        match store.get_delegate(next) {
            Ok(_) => return Ok(Some(run)),
            Err(StoreError::NotFound(_)) => {}
            Err(err) => return Err(err),
        }
        let stop = Stop::blocked(
            RELAUNCH_INTERRUPTED,
            "the daemon stopped before the fresh child started".into(),
        );
        block_run(&store, run, &stop).map(Some)
    }

    fn settle(
        &self,
        store: &ThreadStore,
        id: &str,
        next: DelegateState,
        summary: String,
        view: DelegateCheckpoint,
    ) -> Result<DelegateRun, StoreError> {
        #[cfg(test)]
        {
            let hook = self.checkpoints.before_settle.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        store.settle_handover(id, next, summary, view, Utc::now())
    }

    fn requested_cancel(&self, store: &ThreadStore, id: &str) -> Result<Option<String>, StoreError> {
        let reasons = self
            .cancel_reasons
            .lock()
            .map_err(|_| StoreError::Corrupt("cancel lock poisoned".into()))?;
        if let Some(reason) = reasons.get(id) {
            return Ok(Some(reason.clone()));
        }
        drop(reasons);
        Ok(store.delegate_cancel_intent(id)?.map(|intent| intent.reason))
    }

    /// Records why the chain ended, or that a cancel came first. Delivery then follows the ordinary path.
    fn stop_chain(
        &self,
        store: &ThreadStore,
        event: &mut CompletionEvent,
        mut view: DelegateCheckpoint,
        stop: &Stop,
    ) {
        view.relaunched_as = None;
        view.terminal_reason = Some(stop.reason.into());
        let path = checkpoint_dir(store).map(|dir| dir.join(format!("{}.json", event.run_id)));
        let path = path.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let report = event.summary.as_deref();
        let clean = report.map(|r| without_path(strip_survivor_note(r), &event.run_id, &path));
        let summary = carry_survivor_note(&stop_summary(stop, clean.as_deref()), report);
        event.state = stop.state;
        event.summary = Some(summary.clone());
        match self.settle(store, &event.run_id, stop.state, summary, view) {
            Ok(run) => {
                event.state = run.state;
                event.summary = run.summary;
            }
            Err(err) => eprintln!(
                "child checkpoint outcome for {} not recorded: {err}",
                event.run_id
            ),
        }
    }

    /// The handover could not be recorded. The task is unfinished, so it must not read as done.
    fn refuse(
        &self,
        store: Option<&ThreadStore>,
        view: Option<DelegateCheckpoint>,
        event: &mut CompletionEvent,
        detail: String,
    ) -> bool {
        let stop = Stop::blocked(RELAUNCH_FAILED, detail);
        if let Some(store) = store {
            self.stop_chain(store, event, view.unwrap_or_default(), &stop);
            return false;
        }
        event.state = stop.state;
        event.summary = Some(stop_summary(&stop, event.summary.as_deref()));
        false
    }
}

#[cfg(test)]
impl SessionService {
    pub(crate) fn before_handover_write(&self, hook: impl Fn() + Send + 'static) {
        *self.checkpoints.before_settle.lock().unwrap() = Some(Box::new(hook));
    }

    pub(crate) fn tracked_launches(&self) -> usize {
        self.checkpoints.launches().len()
    }

    pub(crate) fn held_cancels(&self) -> usize {
        self.cancel_reasons.lock().unwrap().len()
    }
}

/// Turns a `continued` run whose replacement never started into a cancelled one.
fn cancel_continued_run(
    store: &ThreadStore,
    run: DelegateRun,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<DelegateRun, StoreError> {
    let mut view = run.checkpoint.unwrap_or_default();
    view.relaunched_as = None;
    view.terminal_reason = None;
    view.latest_checkpoint_path = None;
    let summary = carry_survivor_note(reason, run.summary.as_deref());
    store.transition_with_checkpoint(
        &run.id,
        DelegateState::Cancelled,
        Some(summary),
        Some(view),
        now,
    )
}

/// Turns a `continued` run whose replacement never started into a blocked one, or into a
/// cancelled one when that was requested first.
fn block_run(store: &ThreadStore, run: DelegateRun, stop: &Stop) -> Result<DelegateRun, StoreError> {
    let mut view = run.checkpoint.unwrap_or_default();
    view.relaunched_as = None;
    view.terminal_reason = Some(stop.reason.into());
    let report = run
        .summary
        .as_deref()
        .and_then(|s| s.split_once("\n\n"))
        .map(|(_, report)| report)
        .or(run.summary.as_deref());
    store.settle_handover(&run.id, stop.state, stop_summary(stop, report), view, Utc::now())
}

fn strip_survivor_note(text: &str) -> &str {
    text.rsplit_once(SURVIVOR_NOTE_MARK)
        .map_or(text, |(head, _)| head)
}

fn stop_summary(stop: &Stop, report: Option<&str>) -> String {
    let body = report.map(strip_survivor_note).unwrap_or_default();
    let combined = bounded_summary(format!(
        "{}: {}\n\n{}",
        stop.reason,
        crate::harness_api::redact_text(&stop.detail),
        body,
    ));
    carry_survivor_note(&combined, report)
}

fn bounded_summary(text: String) -> String {
    truncate_at_char_boundary(text.trim_end(), MAX_SUMMARY_BYTES)
        .0
        .to_owned()
}
