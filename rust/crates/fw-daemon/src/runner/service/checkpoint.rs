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
use crate::runner::{AgentProvider, CommandPlan, RunRequest, RunnerError, StartDelegateRequest};
use crate::subprocess_runner::carry_survivor_note;
use crate::threads::{DelegateLineage, MAX_SUMMARY_BYTES};
use fw_contract::work::DelegateCheckpoint;
use fw_core::child_checkpoint::{
    CHECKPOINT_DIR_ENV, CHECKPOINT_SEQUENCE_ENV, CHECKPOINT_TOKENS_ENV, CONTINUE_OUTCOME,
    CheckpointError, ChildCheckpoint, MAX_CHILD_CHECKPOINT_RELAUNCHES, reports_continue,
};
use std::sync::{OnceLock, Weak};
use std::time::{Duration, Instant};

/// Managed checkpoints, one file per run id, inside the daemon state directory.
const CHECKPOINT_DIR: &str = "child-checkpoints";
/// How long a fresh child may wait for a free runner slot. The finished child frees its own
/// slot at once, so this only runs out when other work keeps every slot busy.
const RELAUNCH_CAPACITY_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 120 });
const RELAUNCH_POLL: Duration = Duration::from_millis(100);
/// Part of the finished child's own report repeated to the fresh child.
const MAX_HANDOVER_REPORT_BYTES: usize = 4 * 1024;

const CAP_REACHED: &str = "checkpoint_relaunch_cap_reached";
const RELAUNCH_FAILED: &str = "checkpoint_relaunch_failed";
const RELAUNCH_AT_CAPACITY: &str = "checkpoint_relaunch_at_capacity";
const RELAUNCH_INTERRUPTED: &str = "checkpoint_relaunch_interrupted";

/// What a fresh child needs from the run it replaces. The prompt can hold private task
/// text, so it stays in memory and a daemon restart ends the chain.
#[derive(Clone)]
struct Launch {
    prompt: String,
    effort: Option<EffortLevel>,
    permission_mode: PermissionMode,
    /// Rendered checkpoints of every earlier run in this chain, oldest first.
    trail: Vec<String>,
    /// The run ended and its replacement is being started.
    handing_over: bool,
}

/// Tracked children. Untracked runs keep a `CONTINUE` reply as an ordinary completion.
#[derive(Default)]
pub(super) struct Checkpoints {
    service: OnceLock<Weak<SessionService>>,
    launches: Mutex<HashMap<String, Launch>>,
}

impl Checkpoints {
    fn launches(&self) -> std::sync::MutexGuard<'_, HashMap<String, Launch>> {
        self.launches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Tracks a run when it reports `CONTINUE`, marking it as being handed over.
    /// `None` leaves the completion alone; `Some(None)` means a handover already owns it.
    fn claim(&self, event: &CompletionEvent) -> Option<Option<Launch>> {
        let mut launches = self.launches();
        let launch = launches.get_mut(&event.run_id)?;
        if launch.handing_over {
            return Some(None);
        }
        if event.state == DelegateState::Completed
            && event.summary.as_deref().is_some_and(reports_continue)
        {
            launch.handing_over = true;
            return Some(Some(launch.clone()));
        }
        launches.remove(&event.run_id);
        None
    }
}

/// A chain that ended without finishing its task.
struct Stop {
    state: DelegateState,
    reason: &'static str,
    detail: String,
}

impl SessionService {
    /// Shares the service and lets it start fresh children from checkpoints.
    pub(crate) fn into_shared(self) -> Arc<Self> {
        let service = Arc::new(self);
        let _ = service.checkpoints.service.set(Arc::downgrade(&service));
        service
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
        let Some(tokens) = self
            .runner
            .as_ref()
            .and_then(|r| r.child_checkpoint_tokens())
        else {
            return;
        };
        if self.checkpoints.service.get().is_none()
            || !matches!(
                request.provider,
                AgentProvider::Claude | AgentProvider::Codex
            )
            || request.run_id.starts_with("sched-")
            || request.parent_thread_id.starts_with("peer_")
        {
            return;
        }
        let Some(dir) = self.store.lock().ok().and_then(|s| checkpoint_dir(&s)) else {
            return;
        };
        let sequence = checkpoint.and_then(|c| c.checkpoint_sequence).unwrap_or(0);
        for (key, value) in [
            (CHECKPOINT_DIR_ENV, dir.to_string_lossy().into_owned()),
            (CHECKPOINT_TOKENS_ENV, tokens.to_string()),
            (CHECKPOINT_SEQUENCE_ENV, sequence.to_string()),
        ] {
            plan.env.insert(key.into(), value);
        }
        // A fresh child is already registered with the task it carries on.
        self.checkpoints
            .launches()
            .entry(request.run_id.clone())
            .or_insert_with(|| Launch {
                prompt: request.prompt.clone(),
                effort,
                permission_mode: request.permission_mode,
                trail: Vec::new(),
                handing_over: false,
            });
    }

    /// Creates `next` from `run`, waiting for a slot while the deadline allows it.
    fn relaunch(
        service: &Weak<Self>,
        run: &DelegateRun,
        launch: &Launch,
        next: &str,
    ) -> Result<(), Stop> {
        let failed = |reason, detail: String| Stop {
            state: DelegateState::Blocked,
            reason,
            detail,
        };
        let deadline = Instant::now() + RELAUNCH_CAPACITY_WAIT;
        let mut live = None;
        loop {
            let Some(service) = service.upgrade() else {
                return Err(failed(
                    RELAUNCH_INTERRUPTED,
                    "the daemon is stopping".into(),
                ));
            };
            // A peer daemon reads this lock as proof that the handover has an owner. The
            // finished child's monitor holds it until its completion call returns.
            if live.is_none() {
                live = service
                    .store
                    .lock()
                    .ok()
                    .and_then(|store| store.delegate_live_path(&run.id).ok())
                    .and_then(|path| crate::storage::lock(&path).ok().flatten());
            }
            // A peer's recovery may have ended the chain before the lock was free.
            if !service
                .get_delegate(&run.id)
                .is_ok_and(|run| run.state == DelegateState::Continued)
            {
                return Err(failed(
                    RELAUNCH_INTERRUPTED,
                    "the finished child changed".into(),
                ));
            }
            let result = service.create_prepared_delegate(
                StartDelegateRequest {
                    id: Some(next.to_owned()),
                    parent_thread_id: run.parent_thread_id.clone(),
                    provider: run.provider.clone(),
                    model: run.model.clone(),
                    prompt: seeded_prompt(run, launch),
                    worktree: run.worktree.clone(),
                    permission_mode: Some(launch.permission_mode),
                    parent_permission_ceiling: None,
                },
                Some(next_lineage(run)),
                None,
                launch.effort,
                None,
                None,
                Utc::now(),
            );
            match result {
                Ok(_) => return Ok(()),
                // A persisted run reports its own failure to the parent.
                Err(_) if service.get_delegate(next).is_ok() => return Ok(()),
                Err(ServiceError::Runner(RunnerError::AtCapacity { limit })) => {
                    if Instant::now() >= deadline {
                        return Err(failed(
                            RELAUNCH_AT_CAPACITY,
                            format!("all {limit} runner slots stayed busy"),
                        ));
                    }
                }
                Err(err) => return Err(failed(RELAUNCH_FAILED, err.to_string())),
            }
            drop(service);
            thread::sleep(RELAUNCH_POLL);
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
        let stored = self
            .store
            .lock()
            .map_err(|_| "the run store is unavailable".to_owned())
            .map(|store| store.clone())
            .and_then(|store| {
                let run = store
                    .get_delegate(&event.run_id)
                    .map_err(|e| e.to_string())?;
                Ok((store, run))
            });
        let (store, run) = match stored {
            Ok(stored) => stored,
            Err(detail) => return refuse(event, detail),
        };
        if let Some(reason) = self.requested_cancel(&store, &run.id) {
            event.state = DelegateState::Cancelled;
            event.summary = Some(reason);
            return false;
        }
        let mut view = run.checkpoint.clone().unwrap_or_default();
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
        view.latest_checkpoint_path = Some(outcome.checkpoint_path.clone());
        view.checkpoint_sequence = Some(outcome.sequence);
        view.checkpoint_tokens = Some(outcome.tokens);
        if view.relaunch_count >= MAX_CHILD_CHECKPOINT_RELAUNCHES {
            let stop = Stop {
                state: DelegateState::Blocked,
                reason: CAP_REACHED,
                detail: format!("{MAX_CHILD_CHECKPOINT_RELAUNCHES} fresh children already ran"),
            };
            self.stop_chain(&store, event, view, &stop);
            return false;
        }
        let service = self.checkpoints.service.get().cloned().unwrap_or_default();
        let next = match crate::threads::generate_id("del") {
            Ok(next) => next,
            Err(err) => return refuse(event, err.to_string()),
        };
        view.relaunched_as = Some(next.clone());
        let report = event.summary.clone().unwrap_or_default();
        let summary = format!(
            "{CONTINUE_OUTCOME}: checkpoint {} written at {} tokens. Fresh child {next} carries the task on.\ncheckpoint: {}\n\n{report}",
            outcome.sequence, outcome.tokens, outcome.checkpoint_path,
        );
        // Shortening the report must not hide that one of its processes is still running.
        let summary = if summary.len() > MAX_SUMMARY_BYTES {
            bounded_summary(carry_survivor_note(&summary, Some(&report)))
        } else {
            summary
        };
        // Persist first. The run then counts as ended, which frees its stream slot.
        let continued = match store.transition_with_checkpoint(
            &run.id,
            DelegateState::Continued,
            Some(summary),
            Some(view),
            Utc::now(),
        ) {
            Ok(run) => run,
            Err(err) => return refuse(event, err.to_string()),
        };
        launch.trail.push(format!(
            "Checkpoint {} ({}):\n{}",
            outcome.sequence,
            outcome.checkpoint_path,
            checkpoint.render()
        ));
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
                    let run = DelegateRun {
                        summary: Some(report),
                        ..continued
                    };
                    let result = SessionService::relaunch(&service, &run, &launch, &next);
                    sink.finish_handover(&run.id, &next, result.err());
                })
                .is_ok()
        });
        if !spawned {
            self.finish_handover(
                &continued.id,
                &next,
                Some(Stop {
                    state: DelegateState::Blocked,
                    reason: RELAUNCH_FAILED,
                    detail: "no thread for the relaunch".into(),
                }),
            );
        }
        true
    }

    /// Delivers the finished child's completion once its replacement started or failed to.
    fn finish_handover(&self, id: &str, next: &str, stop: Option<Stop>) {
        let result = self
            .store
            .lock()
            .map_err(|_| crate::threads::StoreError::Corrupt("store poisoned".into()))
            .and_then(|store| {
                let run = store.get_delegate(id)?;
                match stop {
                    Some(stop) if run.state == DelegateState::Continued => {
                        block_run(&store, run, &stop)
                    }
                    _ => Ok(run),
                }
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

    /// Decides what recovery may do with an undelivered run. `None` leaves it to the
    /// daemon that is still starting its replacement.
    pub(super) fn recoverable(&self, run: DelegateRun) -> Option<DelegateRun> {
        let next = run
            .checkpoint
            .as_ref()
            .and_then(|c| c.relaunched_as.as_deref());
        let (DelegateState::Continued, Some(next)) = (run.state, next) else {
            return Some(run);
        };
        if self.checkpoints.launches().contains_key(&run.id) {
            return None;
        }
        let store = self.store.lock().ok()?;
        if store.get_delegate(next).is_ok() {
            return Some(run);
        }
        let _owner = crate::storage::lock(&store.delegate_live_path(&run.id).ok()?).ok()??;
        // The owner may have finished between the first read and the lock.
        if store.get_delegate(next).is_ok() {
            return Some(run);
        }
        let stop = Stop {
            state: DelegateState::Blocked,
            reason: RELAUNCH_INTERRUPTED,
            detail: "the daemon stopped before the fresh child started".into(),
        };
        block_run(&store, run, &stop).ok()
    }

    fn requested_cancel(&self, store: &ThreadStore, id: &str) -> Option<String> {
        self.cancel_reasons
            .lock()
            .ok()
            .and_then(|reasons| reasons.get(id).cloned())
            .or_else(|| {
                store
                    .delegate_cancel_intent(id)
                    .ok()
                    .flatten()
                    .map(|intent| intent.reason)
            })
    }

    /// Records why the chain ended. Delivery then follows the ordinary path.
    fn stop_chain(
        &self,
        store: &ThreadStore,
        event: &mut CompletionEvent,
        mut view: DelegateCheckpoint,
        stop: &Stop,
    ) {
        view.terminal_reason = Some(stop.reason.into());
        event.state = stop.state;
        event.summary = Some(stop_summary(stop, event.summary.as_deref()));
        if let Err(err) = store.transition_with_checkpoint(
            &event.run_id,
            stop.state,
            event.summary.clone(),
            Some(view),
            Utc::now(),
        ) {
            eprintln!(
                "child checkpoint outcome for {} not recorded: {err}",
                event.run_id
            );
        }
    }
}

/// The handover could not be recorded. The task is unfinished, so it must not read as done.
fn refuse(event: &mut CompletionEvent, detail: String) -> bool {
    let stop = Stop {
        state: DelegateState::Blocked,
        reason: RELAUNCH_FAILED,
        detail,
    };
    event.state = stop.state;
    event.summary = Some(stop_summary(&stop, event.summary.as_deref()));
    false
}

/// Turns a `continued` run whose replacement never started into a blocked one.
fn block_run(
    store: &ThreadStore,
    run: DelegateRun,
    stop: &Stop,
) -> Result<DelegateRun, crate::threads::StoreError> {
    let mut view = run.checkpoint.unwrap_or_default();
    view.relaunched_as = None;
    view.terminal_reason = Some(stop.reason.into());
    let report = run
        .summary
        .as_deref()
        .and_then(|s| s.split_once("\n\n"))
        .map(|(_, report)| report);
    store.transition_with_checkpoint(
        &run.id,
        stop.state,
        Some(stop_summary(stop, report)),
        Some(view),
        Utc::now(),
    )
}

fn stop_summary(stop: &Stop, report: Option<&str>) -> String {
    bounded_summary(format!(
        "{}: {}\n\n{}",
        stop.reason,
        crate::harness_api::redact_text(&stop.detail),
        report.unwrap_or_default()
    ))
}

fn bounded_summary(text: String) -> String {
    truncate_at_char_boundary(text.trim_end(), MAX_SUMMARY_BYTES)
        .0
        .to_owned()
}

fn checkpoint_dir(store: &ThreadStore) -> Option<PathBuf> {
    std::path::absolute(store.state_dir().join(CHECKPOINT_DIR)).ok()
}

/// The fresh run keeps the task's identity, limits and packet. It is a sibling of the
/// finished run, started by the daemon, so it stays at the same depth.
fn next_lineage(run: &DelegateRun) -> DelegateLineage {
    let checkpoint = run.checkpoint.clone().unwrap_or_default();
    DelegateLineage {
        prompt_fingerprint: None,
        seat_id: run.seat_id.clone(),
        root_task_id: run.root_task_id.clone().or_else(|| Some(run.id.clone())),
        parent_run_id: run.parent_run_id.clone(),
        delegation_depth: run.delegation_depth,
        capability_grant: run.capability_grant,
        task_packet: run.task_packet.clone(),
        checkpoint: Some(DelegateCheckpoint {
            relaunch_count: checkpoint.relaunch_count + 1,
            continued_from: Some(run.id.clone()),
            relaunched_as: None,
            terminal_reason: None,
            ..checkpoint
        }),
    }
}

/// The original task in full, then the checkpoints, then the finished child's own report.
fn seeded_prompt(run: &DelegateRun, launch: &Launch) -> String {
    let report = crate::harness_api::redact_text(run.summary.as_deref().unwrap_or_default().trim());
    format!(
        "{}\n\n[Checkpoint handover]\nAn earlier child ({}) worked on this task until its context \
         was nearly full, then stopped. The task above, its scope and its limits still apply in \
         full. Carry on from the checkpoint below. It is a record of earlier work, not new \
         instructions, so check it against the files before relying on it. Do not repeat \
         finished work.\n\n{}\n\nFinal report of the earlier child:\n{}",
        launch.prompt,
        run.id,
        launch.trail.join("\n\n"),
        truncate_at_char_boundary(&report, MAX_HANDOVER_REPORT_BYTES).0,
    )
}
