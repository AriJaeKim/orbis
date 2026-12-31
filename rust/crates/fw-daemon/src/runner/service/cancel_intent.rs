//! Service side of the durable delegate cancel intent kept by the thread store.

use super::{ServiceError, SessionService, delivery};
use crate::{
    runner::{CancelOutcome, CompletionEvent, CompletionSink},
    threads::{CancelIntent, DelegateRun, DelegateState, MAX_SUMMARY_BYTES},
};
use chrono::{DateTime, Utc};
use fw_core::child_checkpoint::MAX_CHILD_CHECKPOINT_RELAUNCHES;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime},
};

/// Runs one cancel may visit while it follows a checkpoint chain. A longer walk means the
/// stored chain loops.
const MAX_CANCEL_HOPS: u32 = MAX_CHILD_CHECKPOINT_RELAUNCHES + 1;
/// How long a cancel waits for a child that just ended to say whether it hands over.
const HANDOVER_CLAIM_WAIT: Duration = Duration::from_secs(1);
const HANDOVER_CLAIM_POLL: Duration = Duration::from_millis(10);

/// Files modified this long before the previous pass began are read again,
/// covering a write that was in flight while that pass listed the directory.
const SCAN_OVERLAP: Duration = Duration::from_secs(5);

/// What the previous honoring pass left for the next one.
#[derive(Default)]
pub(super) struct Scan {
    /// Start of the previous pass. `None` makes the next pass read every file.
    since: Option<SystemTime>,
    /// Requests seen but not finished, such as a child leased by a peer, and
    /// delegate files the previous pass could not read.
    retry: BTreeSet<String>,
}

/// A cancel in progress, visible to the event that may race it. Dropped on every way out,
/// errors included, so a finished cancel never touches a later event.
pub(super) struct CancelReason<'a> {
    reasons: &'a Mutex<HashMap<String, String>>,
    id: String,
}

impl Drop for CancelReason<'_> {
    fn drop(&mut self) {
        self.reasons.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.id);
    }
}

pub(super) fn cancel_summary(reason: Option<String>) -> Result<String, ServiceError> {
    if reason.as_ref().is_some_and(|text| text.len() > MAX_SUMMARY_BYTES) {
        return Err(ServiceError::InvalidInput("cancel reason exceeds maximum size".into()));
    }
    Ok(reason
        .map(|r| r.trim().to_owned())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| "cancelled".into()))
}

fn already(run: &DelegateRun) -> ServiceError {
    ServiceError::Conflict(format!("delegate {} is already {}", run.id, run.state))
}

impl SessionService {
    /// Cancel an active delegate run, persisting `cancelled` and emitting a parent wakeup
    /// completion event at most once. Already-cancelled runs return idempotently; completed
    /// or failed runs return [`ServiceError::Conflict`]. A run in the middle of a checkpoint
    /// handover is returned as it stands: its request is recorded and the handover ends
    /// `cancelled`.
    pub fn cancel_delegate(
        &self,
        id: &str,
        reason: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<DelegateRun, ServiceError> {
        self.cancel_hop(id, reason, now, 0)
    }

    /// [`Self::cancel_delegate`] after `hops` other runs of the same chain.
    pub(super) fn cancel_hop(
        &self,
        id: &str,
        reason: Option<String>,
        now: DateTime<Utc>,
        hops: u32,
    ) -> Result<DelegateRun, ServiceError> {
        if hops > MAX_CANCEL_HOPS {
            return Err(ServiceError::Conflict(format!(
                "the checkpoint chain of delegate {id} does not end"
            )));
        }
        let current = match self.get_delegate(id) {
            Ok(run) => run,
            Err(ServiceError::NotFound(_)) => {
                if let Some(pred) = self.find_handover_predecessor(id)? {
                    return self.cancel_hop(&pred, reason, now, hops + 1);
                }
                return Err(ServiceError::NotFound(format!("delegate {id}")));
            }
            Err(err) => return Err(err),
        };
        match current.state {
            DelegateState::Cancelled => return Ok(current),
            DelegateState::Continued => {
                return self.cancel_continued_delegate(current, reason, now, hops);
            }
            state if state.is_terminal() => return Err(already(&current)),
            _ => {}
        }
        let summary = cancel_summary(reason)?;

        // Durable before any signal: a crash or a peer-owned child still ends cancelled.
        let (current, summary) = match self.record_cancel_intent(id, &summary, now) {
            Ok(recorded) => recorded,
            // The run ended after the read above.
            Err(ServiceError::Conflict(_)) => (self.get_delegate(id)?, summary),
            Err(err) => return Err(err),
        };
        match current.state {
            DelegateState::Cancelled => return Ok(current),
            DelegateState::Continued => {
                return self.cancel_continued_delegate(current, Some(summary), now, hops);
            }
            state if state.is_terminal() => return Err(already(&current)),
            _ => {}
        }
        let held = self.hold_cancel_reason(id, &summary);

        // Fence a concurrent launch through terminal persistence when no local
        // handle exists. A peer holding the lease honors the recorded intent itself.
        let outcome = if let Some(cancelled) =
            self.loopback_cancels.lock().unwrap_or_else(PoisonError::into_inner).remove(id)
        {
            cancelled.store(true, std::sync::atomic::Ordering::Release);
            CancelOutcome::Cancelled
        } else {
            match &self.runner {
                Some(runner) => runner.cancel(id).map_err(ServiceError::Runner)?,
                None => CancelOutcome::NotFound,
            }
        };
        let _lease = match outcome {
            CancelOutcome::NotFound => match self.reserve_orphan_cancel(id)? {
                Some(lease) => Some(lease),
                // Only the lease owner may signal the child. The intent stays recorded for it.
                None => return self.get_delegate(id),
            },
            CancelOutcome::Cancelled | CancelOutcome::AlreadyTerminal(DelegateState::Cancelled) => None,
            CancelOutcome::AlreadyTerminal(other) => {
                drop(held);
                return self.cancel_in_handover(id, &summary, now, hops)?.ok_or_else(|| {
                    ServiceError::Conflict(format!("delegate {id} is already {other}"))
                });
            }
        };

        self.coordinated_sink().emit(CompletionEvent {
            state: DelegateState::Cancelled,
            summary: Some(summary.clone()),
            emitted_at: now.to_rfc3339(),
            ..delivery::from_run(&current)
        });
        let persisted = self.get_delegate(id)?;
        if persisted.state.is_terminal() && persisted.state != DelegateState::Continued {
            return Ok(persisted);
        }
        drop(held);
        self.cancel_in_handover(id, &summary, now, hops)?
            .ok_or_else(|| ServiceError::Internal("cancellation persistence failed".into()))
    }

    /// Settles a recorded cancel for a child that ended before it could be signalled.
    /// `None` means no handover owns the run, so its own ending stands.
    fn cancel_in_handover(
        &self,
        id: &str,
        summary: &str,
        now: DateTime<Utc>,
        hops: u32,
    ) -> Result<Option<DelegateRun>, ServiceError> {
        let deadline = Instant::now() + HANDOVER_CLAIM_WAIT;
        loop {
            // Read before the run: a handover stores its outcome before it lets go.
            let handing_over = self.checkpoints.is_handing_over(id);
            let run = self.get_delegate(id)?;
            match (run.state, handing_over) {
                (DelegateState::Cancelled, _) => return Ok(Some(run)),
                (DelegateState::Continued, _) => {
                    return self
                        .cancel_continued_delegate(run, Some(summary.to_owned()), now, hops)
                        .map(Some);
                }
                (state, _) if state.is_terminal() => return Ok(None),
                (_, None) => return Ok(None),
                // The handover reads the recorded request when it stores its outcome.
                (_, Some(true)) => return Ok(Some(run)),
                // The child ended and its report is still on the way.
                (_, Some(false)) if Instant::now() < deadline => thread::sleep(HANDOVER_CLAIM_POLL),
                (_, Some(false)) => return Ok(Some(run)),
            }
        }
    }

    pub(super) fn hold_cancel_reason(&self, id: &str, summary: &str) -> CancelReason<'_> {
        self.cancel_reasons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), summary.to_owned());
        CancelReason { reasons: &self.cancel_reasons, id: id.to_owned() }
    }

    pub(super) fn cancellation_pending(&self, id: &str) -> bool {
        self.cancel_reasons.lock().unwrap_or_else(PoisonError::into_inner).contains_key(id)
    }

    /// `None` means another holder owns the live lease.
    fn reserve_orphan_cancel(&self, id: &str) -> Result<Option<crate::storage::FileLock>, ServiceError> {
        let store = self.store.lock().map_err(|_| ServiceError::Internal("store poisoned".into()))?;
        Ok(crate::storage::lock(&store.delegate_live_path(id)?).map_err(crate::threads::StoreError::Io)?)
    }

    /// Persist the intent before any signal. Returns the stored run and the
    /// reason that won: an earlier request keeps its own reason.
    pub(super) fn record_cancel_intent(
        &self,
        id: &str,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<(DelegateRun, String), ServiceError> {
        let store = self.store.lock().map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        let (run, intent) = store.request_delegate_cancel(id, reason, now)?;
        if run.state.is_terminal()
            && run.state != DelegateState::Cancelled
            && !(run.state == DelegateState::Continued && intent.is_some())
        {
            return Err(ServiceError::Conflict(format!("delegate {id} is already {}", run.state)));
        }
        Ok((run, intent.map_or_else(|| reason.to_owned(), |intent| intent.reason)))
    }

    /// Asks every running delegate to stop before a restart, without waiting.
    pub(crate) fn cancel_all_running(&self) {
        if let Some(runner) = &self.runner {
            runner.cancel_all();
        }
    }

    /// The recorded cancel request for `id`, if any. Read failures report none.
    pub fn delegate_cancel_intent(&self, id: &str) -> Option<CancelIntent> {
        self.store.lock().ok()?.delegate_cancel_intent(id).ok().flatten()
    }

    /// Finish every recorded cancel this daemon is allowed to finish: its own
    /// children and ownerless ones. Children leased by a live peer are left for
    /// that peer's pass. Returns how many runs ended `cancelled`.
    ///
    /// The first pass reads every delegate file. Later passes read only files
    /// changed since the previous pass and requests it could not finish. The
    /// directory is read on a copy of the store handle, not under the store lock.
    pub fn honor_cancel_intents(&self, now: DateTime<Utc>) -> usize {
        let Ok(store) = self.store.lock().map(|store| store.clone()) else { return 0 };
        let Ok(mut scan) = self.cancel_scan.lock() else { return 0 };
        let started = SystemTime::now();
        let (pending, unreadable) = match store.pending_cancel_intents(scan.since, &scan.retry) {
            Ok(found) => found,
            Err(error) => {
                // Keep the old mark so the next pass covers the same files.
                eprintln!("cancel intent scan failed: {error}");
                return 0;
            }
        };
        let mut cancelled = 0;
        let mut retry = unreadable;
        for (run, intent) in pending {
            match self.cancel_delegate(&run.id, Some(intent.reason), now) {
                Ok(run) if run.state == DelegateState::Cancelled => cancelled += 1,
                Ok(run) => drop(retry.insert(run.id)),
                Err(error) => {
                    eprintln!("cancel intent for {} not honored: {error}", run.id);
                    retry.insert(run.id);
                }
            }
        }
        *scan = Scan { since: started.checked_sub(SCAN_OVERLAP), retry };
        cancelled
    }
}
