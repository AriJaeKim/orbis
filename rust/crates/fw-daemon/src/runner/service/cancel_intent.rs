//! Service side of the durable delegate cancel intent kept by the thread store.

use super::{ServiceError, SessionService};
use crate::threads::{CancelIntent, DelegateRun, DelegateState};
use chrono::{DateTime, Utc};
use std::{
    collections::BTreeSet,
    time::{Duration, SystemTime},
};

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

impl SessionService {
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
