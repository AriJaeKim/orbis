//! Operator replay and discard.
use super::{Ledger, TRANSPORT, code, obligation_id};
use fw_contract::delivery::{DeliveryCode, DeliveryRecord, DeliveryState};
use rusqlite::params;

/// Why an operator action was refused.
#[derive(Debug)]
pub(crate) enum ActionError {
    NotFound,
    /// The delivery may have arrived and the caller has not accepted that.
    DuplicateRisk,
    /// The current state does not allow the action.
    InvalidState,
    /// A newer generation replaced this delivery.
    Superseded,
    Unavailable,
}

impl From<rusqlite::Error> for ActionError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

impl Ledger {
    /// The row to replay, if its state and the caller's consent allow that.
    pub(crate) fn replayable(
        &self,
        id: &str,
        accept_possible_duplicate: bool,
    ) -> Result<DeliveryRecord, ActionError> {
        let row = self.latest(id)?;
        match row.state {
            DeliveryState::DeadLetter => Ok(row),
            DeliveryState::Unconfirmed if accept_possible_duplicate => Ok(row),
            DeliveryState::Unconfirmed => Err(ActionError::DuplicateRisk),
            _ => Err(ActionError::InvalidState),
        }
    }

    /// The row to discard, if its state allows that.
    pub(crate) fn discardable(&self, id: &str) -> Result<DeliveryRecord, ActionError> {
        use DeliveryState::{DeadLetter, Pending, RetryWait, Unconfirmed};
        let row = self.latest(id)?;
        if matches!(row.state, Pending | RetryWait | Unconfirmed | DeadLetter) {
            Ok(row)
        } else {
            Err(ActionError::InvalidState)
        }
    }

    /// Start a new generation for a stopped delivery. The caller has marked the
    /// message, which is still queued, as stopped.
    pub(crate) fn replay(
        &mut self,
        id: &str,
        accept_possible_duplicate: bool,
        now_ms: i64,
    ) -> Result<DeliveryRecord, ActionError> {
        let row = self.replayable(id, accept_possible_duplicate)?;
        let unconfirmed = row.state == DeliveryState::Unconfirmed;
        let generation = row.generation.checked_add(1).ok_or(ActionError::InvalidState)?;
        let next = obligation_id(&row.message_id, &row.target, generation);
        let tx = self.write()?;
        // A concurrent action on the same row loses here instead of sending twice.
        if tx.execute(
            "UPDATE delivery_obligations SET state='cancelled', last_code=?3, next_attempt_ms=NULL,
                updated_ms=?4, settled_ms=?4 WHERE obligation_id=?1 AND state=?2",
            params![id, row.state.as_str(), code(DeliveryCode::Superseded), now_ms],
        )? != 1
        {
            return Err(ActionError::InvalidState);
        }
        tx.execute(
            "INSERT INTO delivery_obligations(obligation_id, transport, message_id, target,
                generation, state, possible_duplicate, next_attempt_ms, created_ms, updated_ms)
             VALUES(?1,?2,?3,?4,?5,'pending',?6,?7,?7,?7)",
            params![
                next,
                TRANSPORT,
                row.message_id,
                row.target,
                generation,
                unconfirmed || row.possible_duplicate,
                now_ms,
            ],
        )?;
        tx.commit()?;
        self.get(&next)?.ok_or(ActionError::Unavailable)
    }

    /// Stop trying. An attempt in progress must finish first.
    pub(crate) fn discard(&self, id: &str, now_ms: i64) -> Result<DeliveryRecord, ActionError> {
        self.discardable(id)?;
        let changed = self.db.execute(
            "UPDATE delivery_obligations SET state='cancelled', last_code=?2, next_attempt_ms=NULL,
                updated_ms=?3, settled_ms=?3 WHERE obligation_id=?1
             AND state IN ('pending','retry_wait','unconfirmed','dead_letter')",
            params![id, code(DeliveryCode::Discarded), now_ms],
        )?;
        if changed == 0 {
            return Err(ActionError::InvalidState);
        }
        self.get(id)?.ok_or(ActionError::Unavailable)
    }

    /// The row, provided no newer generation replaced it.
    fn latest(&self, id: &str) -> Result<DeliveryRecord, ActionError> {
        let row = self.get(id)?.ok_or(ActionError::NotFound)?;
        let newest: u32 = self.db.query_row(
            "SELECT max(generation) FROM delivery_obligations
             WHERE transport=?1 AND message_id=?2 AND target=?3",
            params![TRANSPORT, row.message_id, row.target],
            |found| found.get(0),
        )?;
        if newest == row.generation { Ok(row) } else { Err(ActionError::Superseded) }
    }
}
