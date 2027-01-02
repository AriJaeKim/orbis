//! Preemption yield orchestration, Young-Daly checkpoint cadence tracking, and
//! 90-second Gittins near-completion shielding for checkpoint-tracked children.

use super::super::*;
use super::Checkpoints;
use super::files::checkpoint_dir;
use crate::runner::{AgentRunner, CancelOutcome, OutputChunk, OutputStream, RunnerError, RunnerPermit};
use crate::storage::remove_if_present;
use crate::threads::StoreError;
use fw_core::child_checkpoint::{
    CheckpointDraft, CheckpointReason, ChildCheckpoint, PreemptDecision, PreemptYieldOutcome,
    checkpoint_cadence_due, estimated_remaining_secs_from_tokens, evaluate_preemption,
};
use std::time::{Duration, Instant};

/// Bounded wait for a yielded victim to free its runner slot after cancellation.
const PREEMPT_SLOT_WAIT: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 2_000 });
const PREEMPT_SLOT_POLL: Duration = Duration::from_millis(10);
/// Maximum preemption victims attempted per admission call to avoid unbounded loops.
const MAX_PREEMPT_ATTEMPTS: usize = 4;

/// RAII hold that prevents a preempted run's successor relaunch from stealing the freed
/// runner slot before the incoming higher-priority preemptor has claimed and launched in it.
pub(in super::super) struct PreemptSlotHold {
    checkpoints: Arc<Checkpoints>,
    victim_id: String,
}

impl Drop for PreemptSlotHold {
    fn drop(&mut self) {
        self.checkpoints.release_preempt_hold(&self.victim_id);
    }
}

impl Checkpoints {
    pub(super) fn acquire_preempt_hold(self: &Arc<Self>, victim_id: &str) -> PreemptSlotHold {
        let mut holds = self
            .preempt_holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *holds.entry(victim_id.to_owned()).or_insert(0) += 1;
        PreemptSlotHold {
            checkpoints: Arc::clone(self),
            victim_id: victim_id.to_owned(),
        }
    }

    fn release_preempt_hold(&self, victim_id: &str) {
        let mut holds = self
            .preempt_holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = holds.get_mut(victim_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                holds.remove(victim_id);
            }
        }
        self.preempt_cvar.notify_all();
    }

    /// Wait up to `timeout` while a preemptor holds slot priority for `victim_id`.
    /// Returns `true` if a hold is still active when `timeout` elapses.
    pub(super) fn wait_preempt_hold(&self, victim_id: &str, timeout: Duration) -> bool {
        let mut holds = self
            .preempt_holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !holds.contains_key(victim_id) {
            return false;
        }
        let (guard, _) = self
            .preempt_cvar
            .wait_timeout(holds, timeout)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        holds = guard;
        holds.contains_key(victim_id)
    }
}

/// RAII guard that always clears `launch.yielding` if `request_preempt_yield` returns early
/// or panics before committing.
struct YieldGuard {
    checkpoints: Arc<Checkpoints>,
    run_id: String,
    active: bool,
}

impl YieldGuard {
    fn arm(checkpoints: Arc<Checkpoints>, run_id: String) -> Self {
        Self {
            checkpoints,
            run_id,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for YieldGuard {
    fn drop(&mut self) {
        if self.active
            && let Some(launch) = self.checkpoints.launches().get_mut(&self.run_id)
        {
            launch.yielding = false;
        }
    }
}

impl SessionService {
    /// Record scheduling priority and estimated remaining work for a tracked child.
    /// Returns `false` when `run_id` is not tracked for checkpoint handover.
    pub fn set_run_preemption_context(
        &self,
        run_id: &str,
        priority: i32,
        estimated_remaining_secs: Option<u64>,
    ) -> bool {
        let mut launches = self.checkpoints.launches();
        let Some(launch) = launches.get_mut(run_id) else {
            return false;
        };
        launch.priority = Some(priority);
        launch.estimated_remaining_secs = estimated_remaining_secs;
        true
    }

    /// Return the Young-Daly proactive checkpoint cadence, in tokens, for a tracked run.
    #[must_use]
    pub fn checkpoint_cadence_tokens(&self, run_id: &str) -> Option<u64> {
        self.checkpoints
            .launches()
            .get(run_id)
            .map(|launch| launch.cadence_tokens)
    }

    /// True when `current_tokens` has crossed the Young-Daly checkpoint cadence since
    /// the last recorded checkpoint for `run_id`.
    ///
    /// If `current_tokens` dropped below the previously recorded baseline (indicating
    /// context compaction), the reset to `None` is persisted so subsequent growth triggers
    /// at the full cadence interval from `0`.
    #[must_use]
    pub fn is_cadence_checkpoint_due(&self, run_id: &str, current_tokens: u64) -> bool {
        let mut launches = self.checkpoints.launches();
        let Some(launch) = launches.get_mut(run_id) else {
            return false;
        };
        if launch.handing_over || launch.yielding {
            return false;
        }
        if launch
            .last_checkpoint_tokens
            .is_some_and(|last| current_tokens < last)
        {
            launch.last_checkpoint_tokens = None;
        }
        checkpoint_cadence_due(
            current_tokens,
            launch.last_checkpoint_tokens,
            launch.cadence_tokens,
        )
    }

    /// Record that a checkpoint was written at `tokens` for `run_id`, advancing its
    /// Young-Daly cadence baseline.
    pub fn record_cadence_checkpoint(&self, run_id: &str, tokens: u64) -> bool {
        let mut launches = self.checkpoints.launches();
        let Some(launch) = launches.get_mut(run_id) else {
            return false;
        };
        launch.last_checkpoint_tokens = Some(tokens);
        launch.cadence_due = false;
        true
    }

    /// Evaluate whether `incoming_priority` may preempt a tracked run, honoring the
    /// 90-second remaining-work Gittins shield. Returns `None` when `run_id` is not
    /// tracked, is currently yielding, or is already handing over.
    #[must_use]
    pub fn evaluate_run_preemption(
        &self,
        run_id: &str,
        incoming_priority: i32,
        estimated_remaining_secs_override: Option<u64>,
    ) -> Option<PreemptDecision> {
        let launches = self.checkpoints.launches();
        let launch = launches.get(run_id)?;
        if launch.handing_over || launch.yielding || launch.preempt_yielded {
            return None;
        }
        let remaining = estimated_remaining_secs_override.or(launch.estimated_remaining_secs);
        Some(evaluate_preemption(
            launch.priority.unwrap_or(0),
            incoming_priority,
            remaining,
        ))
    }

    /// Select the best tracked preemption victim for work arriving at `incoming_priority`.
    ///
    /// Runs that are already handing over, currently yielding, have priority
    /// `>= incoming_priority`, or are protected by the 90-second Gittins shield are skipped.
    /// Among eligible victims, picks the lowest priority, then the largest remaining work
    /// (unknown treated as unbounded), then lexical run ID for determinism.
    #[must_use]
    pub fn select_preemption_victim(&self, incoming_priority: i32) -> Option<String> {
        let launches = self.checkpoints.launches();
        let mut best: Option<(&str, i32, u64)> = None;
        for (run_id, launch) in launches.iter() {
            if launch.handing_over || launch.yielding || launch.preempt_yielded {
                continue;
            }
            let running_priority = launch.priority.unwrap_or(0);
            if !evaluate_preemption(
                running_priority,
                incoming_priority,
                launch.estimated_remaining_secs,
            )
            .should_preempt()
            {
                continue;
            }
            let remaining_rank = launch.estimated_remaining_secs.unwrap_or(u64::MAX);
            let better = match best {
                None => true,
                Some((best_id, best_prio, best_rem)) => {
                    running_priority < best_prio
                        || (running_priority == best_prio && remaining_rank > best_rem)
                        || (running_priority == best_prio
                            && remaining_rank == best_rem
                            && run_id.as_str() < best_id)
                }
            };
            if better {
                best = Some((run_id.as_str(), running_priority, remaining_rank));
            }
        }
        best.map(|(id, _, _)| id.to_owned())
    }

    /// Write a [`CheckpointReason::PreemptYield`] checkpoint for `run_id` when preemption
    /// is permitted by authoritative tracked priority and the 90-second Gittins shield.
    ///
    /// Preemption eligibility is evaluated under the `launches` lock against the tracked
    /// `Launch` state, falling back to caller-supplied `running_priority` /
    /// `estimated_remaining_secs` only when the tracked fields are unset. Per-run writes
    /// and sequence allocation are serialized, and if completion or handover claims the run
    /// first, this returns [`PreemptYieldOutcome::NotPreemptible`] without leaving an
    /// orphan `<run>.json`.
    #[allow(
        clippy::too_many_arguments,
        reason = "each argument represents an explicit preemption decision or checkpoint input"
    )]
    pub fn request_preempt_yield(
        &self,
        run_id: &str,
        running_priority: i32,
        incoming_priority: i32,
        estimated_remaining_secs: Option<u64>,
        draft: &CheckpointDraft,
        current_tokens: u64,
        now: DateTime<Utc>,
    ) -> Result<PreemptYieldOutcome, ServiceError> {
        let write_lock = {
            let launches = self.checkpoints.launches();
            let Some(launch) = launches.get(run_id) else {
                return Ok(PreemptYieldOutcome::NotPreemptible);
            };
            if launch.handing_over {
                return Ok(PreemptYieldOutcome::NotPreemptible);
            }
            Arc::clone(&launch.write_lock)
        };

        // Serialize per-run preemption writes and sequence allocation.
        let _io_guard = write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let (threshold_tokens, allocated_sequence) = {
            let mut launches = self.checkpoints.launches();
            let Some(launch) = launches.get_mut(run_id) else {
                return Ok(PreemptYieldOutcome::NotPreemptible);
            };
            if launch.handing_over {
                return Ok(PreemptYieldOutcome::NotPreemptible);
            }
            let effective_priority = launch.priority.unwrap_or(running_priority);
            let effective_remaining = launch.estimated_remaining_secs.or(estimated_remaining_secs);
            match evaluate_preemption(effective_priority, incoming_priority, effective_remaining) {
                PreemptDecision::InsufficientPriority => {
                    return Ok(PreemptYieldOutcome::InsufficientPriority);
                }
                PreemptDecision::ShieldedNearCompletion {
                    remaining_work_secs,
                } => {
                    return Ok(PreemptYieldOutcome::ShieldedNearCompletion {
                        remaining_work_secs,
                    });
                }
                PreemptDecision::AllowPreempt => {}
            }
            launch.yielding = true;
            (launch.threshold_tokens, launch.allocated_sequence)
        };
        let mut yield_guard = YieldGuard::arm(Arc::clone(&self.checkpoints), run_id.to_owned());

        let (run_key, dir, base_sequence) = {
            let store = self.read_store()?;
            let run = store.get_delegate(run_id)?;
            if run.state.is_terminal() {
                return Ok(PreemptYieldOutcome::NotPreemptible);
            }
            let Some(dir) = checkpoint_dir(&store) else {
                return Ok(PreemptYieldOutcome::NotPreemptible);
            };
            let base = run
                .checkpoint
                .as_ref()
                .and_then(|c| c.checkpoint_sequence)
                .unwrap_or(0);
            (run.id, dir, base)
        };

        let prior_sequence = ChildCheckpoint::load(&dir, &run_key)
            .ok()
            .map_or(0, |prior| prior.sequence);
        let sequence = prior_sequence
            .max(base_sequence)
            .max(allocated_sequence)
            .checked_add(1)
            .ok_or_else(|| ServiceError::Conflict("checkpoint sequence overflow".into()))?;

        let mut checkpoint = ChildCheckpoint::from_draft_with_reason(
            &run_key,
            sequence,
            current_tokens,
            threshold_tokens,
            CheckpointReason::PreemptYield,
            now.to_rfc3339(),
            draft,
            None,
        );
        let checkpoint_path = checkpoint.write(&dir).map_err(StoreError::Io)?;

        // Re-verify the run did not transition to terminal while writing; clean up if it did.
        let still_active = self
            .read_store()
            .ok()
            .and_then(|store| store.get_delegate(run_id).ok())
            .is_some_and(|run| !run.state.is_terminal());
        if !still_active {
            let _ = remove_if_present(&checkpoint_path);
            return Ok(PreemptYieldOutcome::NotPreemptible);
        }

        let committed = {
            let mut launches = self.checkpoints.launches();
            if let Some(launch) = launches.get_mut(run_id)
                && !launch.handing_over
            {
                launch.last_checkpoint_tokens = Some(current_tokens);
                launch.cadence_due = false;
                launch.last_reason = CheckpointReason::PreemptYield;
                launch.preempt_yielded = true;
                launch.allocated_sequence = sequence;
                launch.yielding = false;
                true
            } else {
                false
            }
        };
        yield_guard.disarm();
        if !committed {
            let _ = remove_if_present(&checkpoint_path);
            return Ok(PreemptYieldOutcome::NotPreemptible);
        }

        Ok(PreemptYieldOutcome::Yielded {
            checkpoint_path,
            sequence,
            tokens: current_tokens,
        })
    }

    /// Observe live stdout output from a tracked child, refreshing Gittins remaining-work
    /// estimates via [`Self::set_run_preemption_context`] and checking Young-Daly cadence
    /// via [`Self::is_cadence_checkpoint_due`] (including persistent compaction resets).
    pub(in super::super) fn observe_checkpoint_output(&self, event: &OutputChunk) {
        if event.stream != OutputStream::Stdout || !self.checkpoints.is_tracked(&event.run_id) {
            return;
        }
        let Some(tokens) = extract_context_tokens(&event.text) else {
            return;
        };
        let Some((priority, existing_remaining, threshold_tokens, elapsed_secs)) = ({
            let mut launches = self.checkpoints.launches();
            launches.get_mut(&event.run_id).map(|launch| {
                launch.observed_tokens = tokens;
                (
                    launch.priority,
                    launch.estimated_remaining_secs,
                    launch.threshold_tokens,
                    launch.started_at.elapsed().as_secs(),
                )
            })
        }) else {
            return;
        };
        if let Some(remaining) =
            estimated_remaining_secs_from_tokens(tokens, threshold_tokens, elapsed_secs)
        {
            let _ = self.set_run_preemption_context(
                &event.run_id,
                priority.unwrap_or(0),
                Some(remaining),
            );
        } else if let (Some(prio), Some(rem)) = (priority, existing_remaining) {
            let _ = self.set_run_preemption_context(&event.run_id, prio, Some(rem));
        }
        let due = self.is_cadence_checkpoint_due(&event.run_id, tokens);
        if due && let Some(launch) = self.checkpoints.launches().get_mut(&event.run_id) {
            launch.cadence_due = true;
        }
    }

    /// Reserve runner capacity for an incoming delegate, preempting a lower-priority
    /// unshielded tracked child when the runner is at capacity.
    ///
    /// Returns the acquired [`RunnerPermit`] together with an optional [`PreemptSlotHold`]
    /// that must remain alive until the preemptor has persisted and launched so the yielded
    /// victim's relaunch cannot steal the freed slot.
    pub(in super::super) fn reserve_capacity_or_preempt(
        &self,
        runner: &Arc<dyn AgentRunner>,
        incoming_priority: Option<i32>,
        now: DateTime<Utc>,
    ) -> Result<(RunnerPermit, Option<PreemptSlotHold>), ServiceError> {
        match runner.reserve_capacity() {
            Ok(permit) => Ok((permit, None)),
            Err(RunnerError::AtCapacity { limit }) => {
                let Some(incoming_priority) = incoming_priority else {
                    return Err(ServiceError::Runner(RunnerError::AtCapacity { limit }));
                };
                for _ in 0..MAX_PREEMPT_ATTEMPTS {
                    let Some((victim_id, hold)) =
                        self.try_preempt_victim(runner, incoming_priority, now)?
                    else {
                        break;
                    };
                    let deadline = Instant::now() + PREEMPT_SLOT_WAIT;
                    loop {
                        match runner.reserve_capacity() {
                            Ok(permit) => return Ok((permit, Some(hold))),
                            Err(RunnerError::AtCapacity { .. }) if Instant::now() < deadline => {
                                thread::sleep(PREEMPT_SLOT_POLL);
                            }
                            Err(RunnerError::AtCapacity { .. }) => {
                                // Victim did not free its slot in time; try next candidate or fail.
                                let _ = victim_id;
                                break;
                            }
                            Err(err) => return Err(ServiceError::Runner(err)),
                        }
                    }
                }
                Err(ServiceError::Runner(RunnerError::AtCapacity { limit }))
            }
            Err(err) => Err(ServiceError::Runner(err)),
        }
    }

    /// Select one eligible victim, persist its `PreemptYield` checkpoint, and stop its
    /// running child while holding slot priority for the preemptor.
    fn try_preempt_victim(
        &self,
        runner: &Arc<dyn AgentRunner>,
        incoming_priority: i32,
        now: DateTime<Utc>,
    ) -> Result<Option<(String, PreemptSlotHold)>, ServiceError> {
        let Some(victim_id) = self.select_preemption_victim(incoming_priority) else {
            return Ok(None);
        };
        let hold = self.checkpoints.acquire_preempt_hold(&victim_id);
        let Some((victim_priority, observed_tokens, prompt)) = ({
            let launches = self.checkpoints.launches();
            launches.get(&victim_id).map(|launch| {
                (
                    launch.priority.unwrap_or(0),
                    launch.observed_tokens,
                    launch.prompt.clone(),
                )
            })
        }) else {
            return Ok(None);
        };
        let draft = self.preempt_draft_for_victim(&victim_id, &prompt);
        let outcome = self.request_preempt_yield(
            &victim_id,
            victim_priority,
            incoming_priority,
            None,
            &draft,
            observed_tokens,
            now,
        )?;
        let PreemptYieldOutcome::Yielded { .. } = outcome else {
            return Ok(None);
        };
        match runner.cancel(&victim_id) {
            Ok(CancelOutcome::Cancelled | CancelOutcome::AlreadyTerminal(_)) => {
                Ok(Some((victim_id, hold)))
            }
            Ok(CancelOutcome::NotFound) | Err(_) => {
                if let Some(launch) = self.checkpoints.launches().get_mut(&victim_id) {
                    launch.preempt_yielded = false;
                }
                Ok(None)
            }
        }
    }

    /// Reuse any richer on-disk checkpoint written by `fw-hooks` (files, remaining steps,
    /// branch, progress) when constructing a daemon-initiated `PreemptYield` draft.
    fn preempt_draft_for_victim(&self, victim_id: &str, prompt: &str) -> CheckpointDraft {
        let prior = self
            .read_store()
            .ok()
            .and_then(|store| checkpoint_dir(&store))
            .and_then(|dir| ChildCheckpoint::load(&dir, victim_id).ok());
        if let Some(prior) = prior {
            CheckpointDraft {
                goal: if prior.goal.is_empty() {
                    prompt.to_owned()
                } else {
                    prior.goal
                },
                progress: prior.progress,
                remaining: prior.remaining,
                files: prior.files,
                branch: prior.branch,
            }
        } else {
            CheckpointDraft {
                goal: prompt.to_owned(),
                progress: "Yielded runner slot for higher-priority preemption.".into(),
                remaining: Vec::new(),
                files: Vec::new(),
                branch: None,
            }
        }
    }
}

/// Extract the latest per-request context token count from Claude or Codex JSON output lines.
fn extract_context_tokens(text: &str) -> Option<u64> {
    let mut latest = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') || !trimmed.contains("input_tokens") {
            continue;
        }
        let Ok(row) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if let Some(tokens) = tokens_from_json(&row)
            && tokens > 0
        {
            latest = Some(tokens);
        }
    }
    latest
}

fn tokens_from_json(row: &serde_json::Value) -> Option<u64> {
    let claude_usage = |usage: &serde_json::Value| -> Option<u64> {
        let input = usage["input_tokens"].as_u64()?;
        let cache_create = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        let cache_read = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
        Some(input.saturating_add(cache_create).saturating_add(cache_read))
    };
    if let Some(tokens) = claude_usage(&row["message"]["usage"]) {
        return Some(tokens);
    }
    if let Some(tokens) = row["payload"]["info"]["last_token_usage"]["input_tokens"].as_u64() {
        return Some(tokens);
    }
    if let Some(tokens) = claude_usage(&row["usage"]) {
        return Some(tokens);
    }
    None
}
