//! Service side of the durable delegate cancel intent kept by the thread store.

use super::{ServiceError, SessionService};
use crate::threads::{CancelIntent, DelegateRun, DelegateState};
use chrono::{DateTime, Utc};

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
        if run.state.is_terminal() && run.state != DelegateState::Cancelled {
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
    pub fn honor_cancel_intents(&self, now: DateTime<Utc>) -> usize {
        let pending = {
            let Ok(store) = self.store.lock() else { return 0 };
            match store.pending_cancel_intents() {
                Ok(pending) => pending,
                Err(error) => {
                    eprintln!("cancel intent scan failed: {error}");
                    return 0;
                }
            }
        };
        let mut cancelled = 0;
        for (run, intent) in pending {
            match self.cancel_delegate(&run.id, Some(intent.reason), now) {
                Ok(run) if run.state == DelegateState::Cancelled => cancelled += 1,
                Ok(_) => {}
                Err(error) => eprintln!("cancel intent for {} not honored: {error}", run.id),
            }
        }
        cancelled
    }
}
