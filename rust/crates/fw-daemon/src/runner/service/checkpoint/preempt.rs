//! Preemption yield orchestration, Young-Daly checkpoint cadence tracking, and
//! 90-second Gittins near-completion shielding for checkpoint-tracked children.

use super::super::*;
use super::files::checkpoint_dir;
use crate::threads::StoreError;
use fw_core::child_checkpoint::{
    CheckpointDraft, CheckpointReason, ChildCheckpoint, PreemptDecision, PreemptYieldOutcome,
    checkpoint_cadence_due, evaluate_preemption,
};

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
        launch.priority = priority;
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
    #[must_use]
    pub fn is_cadence_checkpoint_due(&self, run_id: &str, current_tokens: u64) -> bool {
        let launches = self.checkpoints.launches();
        let Some(launch) = launches.get(run_id) else {
            return false;
        };
        if launch.handing_over {
            return false;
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
        true
    }

    /// Evaluate whether `incoming_priority` may preempt a tracked run, honoring the
    /// 90-second remaining-work Gittins shield. Returns `None` when `run_id` is not
    /// tracked or is already handing over.
    #[must_use]
    pub fn evaluate_run_preemption(
        &self,
        run_id: &str,
        incoming_priority: i32,
        estimated_remaining_secs_override: Option<u64>,
    ) -> Option<PreemptDecision> {
        let launches = self.checkpoints.launches();
        let launch = launches.get(run_id)?;
        if launch.handing_over {
            return None;
        }
        let remaining = estimated_remaining_secs_override.or(launch.estimated_remaining_secs);
        Some(evaluate_preemption(
            launch.priority,
            incoming_priority,
            remaining,
        ))
    }

    /// Select the best tracked preemption victim for work arriving at `incoming_priority`.
    ///
    /// Runs that are already handing over, have priority `>= incoming_priority`, or are
    /// protected by the 90-second Gittins shield are skipped. Among eligible victims,
    /// picks the lowest priority, then the largest remaining work (unknown treated as
    /// unbounded), then lexical run ID for determinism.
    #[must_use]
    pub fn select_preemption_victim(&self, incoming_priority: i32) -> Option<String> {
        let launches = self.checkpoints.launches();
        let mut best: Option<(&str, i32, u64)> = None;
        for (run_id, launch) in launches.iter() {
            if launch.handing_over {
                continue;
            }
            if !evaluate_preemption(
                launch.priority,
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
                    launch.priority < best_prio
                        || (launch.priority == best_prio && remaining_rank > best_rem)
                        || (launch.priority == best_prio
                            && remaining_rank == best_rem
                            && run_id.as_str() < best_id)
                }
            };
            if better {
                best = Some((run_id.as_str(), launch.priority, remaining_rank));
            }
        }
        best.map(|(id, _, _)| id.to_owned())
    }

    /// Write a [`CheckpointReason::PreemptYield`] checkpoint for `run_id` when preemption
    /// is permitted by priority and the 90-second Gittins shield.
    ///
    /// Unlike `ContextThreshold`, a `PreemptYield` checkpoint is valid below
    /// `threshold_tokens`, allowing the child to yield its runner slot cleanly and hand
    /// over to a fresh successor when capacity returns.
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
        match evaluate_preemption(running_priority, incoming_priority, estimated_remaining_secs) {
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

        let threshold_tokens = {
            let launches = self.checkpoints.launches();
            let Some(launch) = launches.get(run_id) else {
                return Ok(PreemptYieldOutcome::NotPreemptible);
            };
            if launch.handing_over {
                return Ok(PreemptYieldOutcome::NotPreemptible);
            }
            launch.threshold_tokens
        };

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

        if let Some(launch) = self.checkpoints.launches().get_mut(run_id)
            && !launch.handing_over
        {
            launch.last_checkpoint_tokens = Some(current_tokens);
            launch.last_reason = CheckpointReason::PreemptYield;
            launch.priority = running_priority;
            launch.estimated_remaining_secs = estimated_remaining_secs;
        }

        Ok(PreemptYieldOutcome::Yielded {
            checkpoint_path,
            sequence,
            tokens: current_tokens,
        })
    }
}
