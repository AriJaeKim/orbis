//! A T3 launch is a one-shot capability. Only its bound worker can submit an outcome.
use super::*;
use crate::dispatch_eval::{ProviderKind, TaskKind};
use crate::model_registry::{ModelRegistry, WorkerOutcome};

pub(crate) const SCOPE: &str = "dispatch-t3";

pub(crate) fn valid_worker_id(id: &str) -> bool {
    const MAX_WORKER_ID_BYTES: usize = 256;
    !id.is_empty()
        && id.len() <= MAX_WORKER_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:%".contains(&byte))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Assignment {
    pub provider: ProviderKind,
    pub model: String,
    pub task_kind: TaskKind,
    pub worktree: bool,
    pub probe: bool,
    pub worker_id: Option<String>,
    pub outcome: Option<WorkerOutcome>,
    pub projected: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub run_id: String,
    pub worker_id: String,
    pub provider: ProviderKind,
    pub model: String,
    pub worktree: bool,
}

pub(super) fn reported(prior: &Receipt, row: &Receipt) -> bool {
    let Some(old) = &prior.worker else {
        return false;
    };
    let Some(new) = &row.worker else {
        return old.worker_id.is_none() && row.status == Some(204) && row.peer.is_none();
    };
    (old.worker_id.is_none() || old.worker_id == new.worker_id)
        && old.provider == new.provider
        && old.model == new.model
        && old.worktree == new.worktree
        && old.task_kind == new.task_kind
        && old.probe == new.probe
        && new.outcome.is_some()
        && (row.status != Some(502) || (old.outcome.is_none() && row.phase == Phase::OutcomeUnknown))
}

fn active_assignment(row: &Receipt) -> Option<&Assignment> {
    // Older daemon restarts and gateway failures can leave a live worker unknown.
    row.worker.as_deref().filter(|_| matches!(row.phase, Phase::Submitted | Phase::OutcomeUnknown))
}

// Serialize a definitive negative launch acknowledgement with started and
// complete. Never infer non-launch from elapsed time or daemon liveness.
pub(crate) fn not_started(dir: &Path, id: &str, run: &str) -> io::Result<Option<Receipt>> {
    let key = digest(&(SCOPE, id))?;
    mutate(dir, |rows, now| {
        let Some(row) = rows.iter_mut().find(|r| r.key == key && r.root == run) else {
            return Ok((None, false));
        };
        if row.phase == Phase::Confirmed && row.status == Some(204) && row.worker.is_none() {
            return Ok((Some(row.clone()), false));
        }
        if !matches!(row.phase, Phase::Submitted | Phase::OutcomeUnknown)
            || !row.worker.as_ref().is_some_and(|w| w.worker_id.is_none())
        {
            return Ok((None, false));
        }
        // Retain the deduplication key through the ordinary receipt TTL.
        // No worker ran, so there is no outcome to project into model health.
        row.worker = None;
        row.phase = Phase::Confirmed;
        row.status = Some(204);
        row.finished_ms = Some(now.max(row.owner.heartbeat_ms));
        Ok((Some(row.clone()), true))
    })
}

pub(crate) fn active_count(dir: &Path) -> io::Result<usize> {
    mutate(dir, |rows, _| {
        Ok((
            rows.iter().filter_map(active_assignment).count(),
            false,
        ))
    })
}

impl Ticket {
    /// Persist the selected plan before revealing launch authority to the caller.
    pub(crate) fn assign(&self, assignment: Assignment) -> io::Result<bool> {
        mutate(&self.dir, |rows, _| {
            if assignment.probe
                && rows.iter().any(|row| {
                    active_assignment(row)
                        .is_some_and(|w| w.provider == assignment.provider && w.probe)
                })
            {
                return Ok((false, false));
            }
            let row = self.owned(rows)?;
            if row.phase != Phase::Submitted || row.worker.is_some() {
                return Err(storage::invalid("invalid worker claim"));
            }
            row.worker = Some(Box::new(assignment));
            Ok((true, true))
        })
    }
}

pub(crate) fn report(
    dir: &Path,
    id: &str,
    binding: Binding,
    outcome: Option<WorkerOutcome>,
) -> io::Result<Option<Receipt>> {
    let key = digest(&(SCOPE, id))?;
    let result = mutate(dir, |rows, now| {
        if rows.iter().any(|row| {
            row.key != key
                && row
                    .worker
                    .as_ref()
                    .and_then(|worker| worker.worker_id.as_ref())
                    == Some(&binding.worker_id)
        }) {
            return Ok((None, false));
        }
        let Some(row) = rows
            .iter_mut()
            .find(|r| r.key == key && r.root == binding.run_id)
        else {
            return Ok((None, false));
        };
        let Some(worker) = row.worker.as_mut() else {
            return Ok((None, false));
        };
        if worker.provider != binding.provider
            || worker.model != binding.model
            || worker.worktree != binding.worktree
            || worker
                .worker_id
                .as_ref()
                .is_some_and(|w| w != &binding.worker_id)
        {
            return Ok((None, false));
        }
        if let Some(outcome) = outcome {
            // A completion cannot claim an unbound run, even after a restart.
            if worker.worker_id.is_none()
                || !outcome.valid()
            {
                return Ok((None, false));
            }
            if let Some(prior) = &worker.outcome {
                if prior == &outcome {
                    return Ok((Some(row.clone()), false));
                }
                // The original bound worker can reconcile a gateway failure
                // with a definitive result. Keep the first projected sample.
                if row.phase != Phase::OutcomeUnknown || outcome.http_status == 502 {
                    return Ok((None, false));
                }
            }
            row.status = Some(outcome.http_status);
            row.phase = if outcome.http_status == 502 {
                Phase::OutcomeUnknown
            } else {
                Phase::Confirmed
            };
            row.finished_ms = Some(now.max(row.owner.heartbeat_ms));
            worker.outcome = Some(outcome);
        } else {
            worker.worker_id = Some(binding.worker_id);
        }
        Ok((Some(row.clone()), true))
    })?;
    if result.as_ref().is_some_and(|r| r.status.is_some()) {
        project(dir)?;
    }
    Ok(result)
}

/// A crash between the journal commit and profile update leaves a replayable projection.
/// The registry deduplicates on run id, including a crash after its own atomic rename.
pub(super) fn project(dir: &Path) -> io::Result<()> {
    mutate(dir, |rows, _| {
        let registry = ModelRegistry::new(dir);
        let mut changed = false;
        for row in rows.iter_mut() {
            let Some(worker) = row.worker.as_mut() else {
                continue;
            };
            if !worker.projected
                && let Some(outcome) = &worker.outcome
            {
                registry
                    .record_worker(
                        &row.root,
                        worker.provider,
                        &worker.model,
                        worker.task_kind,
                        row.finished_ms
                            .ok_or_else(|| storage::invalid("missing completion time"))?,
                        outcome,
                    )
                    .map_err(|_| storage::invalid("worker projection unavailable"))?;
                worker.projected = true;
                changed = true;
            }
        }
        Ok(((), changed))
    })
}
