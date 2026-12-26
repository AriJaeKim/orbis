//! Canonical record of what the daemon still owes each T3 mailbox recipient.
//!
//! One row per message and generation. A row says how delivery stands, never
//! what the message contains. States: `pending` -> `attempting` -> `delivered`,
//! `retry_wait`, `unconfirmed`, `dead_letter` or `cancelled`. An `unconfirmed`
//! row may already have arrived, so only an operator can send it again.
#![forbid(unsafe_code)]

use crate::{execution_journal::Owner, t3_chat::SendOutcome};
use fw_contract::delivery::{DeliveryCode, DeliveryCounts, DeliveryRecord, DeliveryState};
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, types::Type,
};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path};

mod actions;
mod dead_targets;
mod holds;
mod recovery;
mod schema;
#[cfg(test)]
mod tests;

pub(crate) use actions::ActionError;
pub(crate) use holds::{ANY_TARGET, active_holds, provider_name, report, settings_or_default};
/// Bind the durable delivery adapter at construction, including in tests.
impl crate::wake_router::WakeRouter {
    pub(crate) fn open(
        config: crate::wake_router::WakeConfig,
        dir: &std::path::Path,
    ) -> std::io::Result<Option<std::sync::Arc<Self>>> {
        Self::open_with(
            config,
            dir,
            crate::ports::delivery::DeliveryOps {
                report,
                active_holds,
            },
        )
    }
}
pub(crate) use schema::maintain_store;

pub(crate) const DATABASE: &str = "delivery-obligations.sqlite3";
const LOCK: &str = "delivery-obligations.lock";
/// The only transport today. Part of the obligation id.
const TRANSPORT: &str = "t3";

pub(crate) const MAX_DELIVERY_ATTEMPTS: u32 = 6;
const RETRY_BASE_MS: u64 = 15_000;
const RETRY_MAX_MS: u64 = 300_000;
/// Longest single wait taken from a hold before it is evaluated again.
const RETRY_AFTER_MAX_MS: i64 = 900_000;
const OFFLINE_RECHECK_MS: i64 = 30_000;
const TARGET_RECHECK_MS: i64 = 60_000;
const OBLIGATION_MAX_AGE_MS: i64 = 72 * 60 * 60 * 1000;
const SETTLED_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_SETTLED_ROWS: i64 = 2_000;

const COLUMNS: &str = "obligation_id, seq, transport, message_id, target, generation, state,
    attempts, last_code, possible_duplicate, next_attempt_ms, created_ms, updated_ms, probe";

/// A row plus the recovery flag that the API does not expose.
#[derive(Debug, Clone)]
pub(crate) struct Obligation {
    pub record: DeliveryRecord,
    /// Only the original send receipt may be looked up.
    pub probe: bool,
}

pub(crate) struct Ledger {
    db: Connection,
}

fn code(value: DeliveryCode) -> &'static str {
    value.as_str()
}

fn invalid_text(column: usize) -> rusqlite::Error {
    rusqlite::Error::InvalidColumnType(column, "unknown value".into(), Type::Text)
}

fn parse_code(value: &str, column: usize) -> rusqlite::Result<DeliveryCode> {
    DeliveryCode::parse(value).ok_or_else(|| invalid_text(column))
}

fn obligation(row: &Row<'_>) -> rusqlite::Result<Obligation> {
    let state: String = row.get(6)?;
    let last_code: Option<String> = row.get(8)?;
    Ok(Obligation {
        record: DeliveryRecord {
            id: row.get(0)?,
            seq: row.get::<_, i64>(1)?.unsigned_abs(),
            transport: row.get(2)?,
            message_id: row.get(3)?,
            target: row.get(4)?,
            generation: row.get(5)?,
            state: DeliveryState::parse(&state).ok_or_else(|| invalid_text(6))?,
            attempts: row.get(7)?,
            last_code: last_code.map(|value| parse_code(&value, 8)).transpose()?,
            possible_duplicate: row.get(9)?,
            next_attempt_ms: row.get(10)?,
            created_ms: row.get(11)?,
            updated_ms: row.get(12)?,
        },
        probe: row.get(13)?,
    })
}

/// One row by id. `db` may be an open transaction.
fn find(db: &Connection, id: &str) -> rusqlite::Result<Option<DeliveryRecord>> {
    let sql = format!("SELECT {COLUMNS} FROM delivery_obligations WHERE obligation_id=?1");
    Ok(db
        .query_row(&sql, [id], obligation)
        .optional()?
        .map(|row| row.record))
}

pub(crate) fn obligation_id(message_id: &str, target: &str, generation: u32) -> String {
    let key = format!("v1\0{TRANSPORT}\0{message_id}\0{target}\0{generation}");
    hex::encode(Sha256::digest(key.as_bytes()))
}

/// Request key given to the send journal. Generation 0 keeps the key used before
/// this ledger existed, so earlier receipts still settle their messages.
pub(crate) fn request_key(message_id: &str, generation: u32) -> String {
    if generation == 0 {
        format!("mbx:{message_id}")
    } else {
        format!("mbx:{message_id}:r{generation}")
    }
}

impl Ledger {
    /// Open for writing. Creates the database on first use.
    pub(crate) fn open(dir: &Path) -> rusqlite::Result<Self> {
        schema::connect(dir).map(|db| Self { db })
    }

    /// Open for reading. `None` means nothing was ever recorded.
    pub(crate) fn open_existing(dir: &Path) -> rusqlite::Result<Option<Self>> {
        if schema::exists(dir)? {
            Self::open(dir).map(Some)
        } else {
            Ok(None)
        }
    }

    fn write(&mut self) -> rusqlite::Result<Transaction<'_>> {
        self.db
            .transaction_with_behavior(TransactionBehavior::Immediate)
    }

    /// Latest generation for a queued message, created on first sight. A message
    /// past the age limit is recorded as expired, so a pruned row cannot revive it.
    pub(crate) fn ensure(
        &self,
        message_id: &str,
        target: &str,
        queued_ms: i64,
        now_ms: i64,
    ) -> rusqlite::Result<Obligation> {
        let latest = format!(
            "SELECT {COLUMNS} FROM delivery_obligations WHERE transport=?1 AND message_id=?2
             AND target=?3 ORDER BY generation DESC LIMIT 1"
        );
        let key = params![TRANSPORT, message_id, target];
        if let Some(row) = self.db.query_row(&latest, key, obligation).optional()? {
            return Ok(row);
        }
        let expired = now_ms.saturating_sub(queued_ms) >= OBLIGATION_MAX_AGE_MS;
        self.db.execute(
            "INSERT INTO delivery_obligations(obligation_id, transport, message_id, target,
                generation, state, last_code, next_attempt_ms, created_ms, updated_ms, settled_ms)
             VALUES(?1,?2,?3,?4,0,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(transport, message_id, target, generation) DO NOTHING",
            params![
                obligation_id(message_id, target, 0),
                TRANSPORT,
                message_id,
                target,
                if expired { "dead_letter" } else { "pending" },
                expired.then_some(code(DeliveryCode::Expired)),
                (!expired).then_some(now_ms),
                queued_ms,
                now_ms,
                expired.then_some(now_ms),
            ],
        )?;
        self.db.query_row(&latest, key, obligation)
    }

    /// Stop waiting rows past the age limit. One that might have been sent stays
    /// open for the operator instead of being reported as undelivered.
    pub(crate) fn expire(&self, now_ms: i64) -> rusqlite::Result<usize> {
        // No wait is this long. The clock moved back since the row was saved.
        self.db.execute(
            "UPDATE delivery_obligations SET next_attempt_ms=?1, updated_ms=?1
             WHERE state IN ('pending','retry_wait') AND next_attempt_ms > ?2",
            params![now_ms, now_ms.saturating_add(RETRY_AFTER_MAX_MS)],
        )?;
        self.db.execute(
            "UPDATE delivery_obligations SET
                state=CASE probe WHEN 1 THEN 'unconfirmed' ELSE 'dead_letter' END,
                last_code=CASE probe WHEN 1 THEN ?1 ELSE ?2 END,
                settled_ms=CASE probe WHEN 1 THEN NULL ELSE ?3 END,
                next_attempt_ms=NULL, updated_ms=?3
             WHERE state IN ('pending','retry_wait') AND created_ms <= ?4",
            params![
                code(DeliveryCode::Unconfirmed),
                code(DeliveryCode::Expired),
                now_ms,
                now_ms.saturating_sub(OBLIGATION_MAX_AGE_MS),
            ],
        )
    }

    /// Close open rows whose message the recipient already took or the mailbox dropped.
    /// `queued` was read at `read_ms`. A row written since may belong to a newer message.
    /// One write transaction covers the read and the updates.
    pub(crate) fn cancel_missing(
        &mut self,
        queued: &HashSet<&str>,
        read_ms: i64,
        now_ms: i64,
    ) -> rusqlite::Result<usize> {
        let tx = self.write()?;
        let open: Vec<(String, String)> = tx
            .prepare(
                "SELECT obligation_id, message_id FROM delivery_obligations
                 WHERE state IN ('pending','retry_wait','unconfirmed') AND updated_ms < ?1",
            )?
            .query_map([read_ms], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut closed = 0;
        for (id, _) in open
            .iter()
            .filter(|(_, message)| !queued.contains(message.as_str()))
        {
            closed += tx.execute(
                "UPDATE delivery_obligations SET state='cancelled', last_code=?2,
                    next_attempt_ms=NULL, updated_ms=?3, settled_ms=?3
                 WHERE obligation_id=?1 AND state IN ('pending','retry_wait','unconfirmed')
                 AND updated_ms < ?4",
                params![id, code(DeliveryCode::MessageGone), now_ms, read_ms],
            )?;
        }
        tx.commit()?;
        Ok(closed)
    }

    /// Take a due row for this worker and count the attempt.
    pub(crate) fn claim(&self, id: &str, me: &Owner, now_ms: i64) -> rusqlite::Result<bool> {
        let start_s = me.start_s.and_then(|s| i64::try_from(s).ok());
        Ok(self.db.execute(
            "UPDATE delivery_obligations SET state='attempting', attempts=attempts+1,
                next_attempt_ms=NULL, updated_ms=?2, owner_pid=?3, owner_start_s=?4,
                owner_epoch=?5, owner_heartbeat_ms=?2
             WHERE obligation_id=?1 AND state IN ('pending','retry_wait') AND next_attempt_ms <= ?2",
            params![id, now_ms, me.pid, start_s, me.epoch],
        )? == 1)
    }

    /// Record the result of a claimed attempt. Only the claiming worker may do so.
    pub(crate) fn settle(
        &self,
        claimed: &Obligation,
        me: &Owner,
        outcome: SendOutcome,
        now_ms: i64,
    ) -> rusqlite::Result<Option<DeliveryState>> {
        use DeliveryState::{DeadLetter, Delivered, RetryWait, Unconfirmed};
        // The claim added this attempt. A wait on the recipient gives it back.
        let spent = claimed.record.attempts.saturating_add(1);
        let wait = |reason, delay| {
            (
                RetryWait,
                Some(reason),
                claimed.record.attempts,
                Some(delay),
            )
        };
        let retry = |reason| {
            if spent < MAX_DELIVERY_ATTEMPTS {
                let delay =
                    fw_core::backoff::exponential_backoff_ms(spent, RETRY_BASE_MS, RETRY_MAX_MS);
                (RetryWait, Some(reason), spent, Some(delay))
            } else if claimed.probe {
                (Unconfirmed, Some(DeliveryCode::Unconfirmed), spent, None)
            } else {
                (DeadLetter, Some(reason), spent, None)
            }
        };
        let (state, reason, attempts, delay) = match outcome {
            SendOutcome::Delivered { .. } => (Delivered, None, spent, None),
            SendOutcome::Offline => wait(DeliveryCode::Offline, OFFLINE_RECHECK_MS),
            SendOutcome::WaitingForAnswer => {
                wait(DeliveryCode::WaitingForAnswer, OFFLINE_RECHECK_MS)
            }
            SendOutcome::NotAuthorized | SendOutcome::Estopped => {
                wait(DeliveryCode::NotAuthorized, OFFLINE_RECHECK_MS)
            }
            SendOutcome::TargetGone { code } => wait(code, TARGET_RECHECK_MS),
            // The journal writes its receipt before it sends. No receipt, no send.
            SendOutcome::ReceiptMissing => wait(DeliveryCode::OwnerLost, 0),
            SendOutcome::Restricted => retry(DeliveryCode::Restricted),
            SendOutcome::NotSendable => retry(DeliveryCode::NotSendable),
            SendOutcome::Failed => retry(DeliveryCode::SendFailed),
            SendOutcome::Conflict => (DeadLetter, Some(DeliveryCode::RequestConflict), spent, None),
            SendOutcome::Unconfirmed => (Unconfirmed, Some(DeliveryCode::Unconfirmed), spent, None),
        };
        let probe = claimed.probe && state == RetryWait && outcome != SendOutcome::ReceiptMissing;
        let changed = self.db.execute(
            "UPDATE delivery_obligations SET state=?4, last_code=?5, attempts=?6, next_attempt_ms=?7,
                probe=?8, updated_ms=?9, settled_ms=?10, owner_pid=NULL, owner_start_s=NULL,
                owner_epoch=NULL, owner_heartbeat_ms=NULL
             WHERE obligation_id=?1 AND owner_pid=?2 AND owner_epoch=?3 AND state='attempting'",
            params![
                claimed.record.id,
                me.pid,
                me.epoch,
                state.as_str(),
                reason.map(code),
                attempts,
                delay.map(|delay| now_ms.saturating_add(delay)),
                probe,
                now_ms,
                matches!(state, Delivered | DeadLetter).then_some(now_ms),
            ],
        )?;
        Ok((changed == 1).then_some(state))
    }

    /// Put a waiting row back without an attempt, because a hold or dead target applies.
    pub(crate) fn defer(
        &self,
        id: &str,
        reason: DeliveryCode,
        until_ms: i64,
        now_ms: i64,
    ) -> rusqlite::Result<()> {
        let state = if reason == DeliveryCode::AuthHold {
            "pending"
        } else {
            "retry_wait"
        };
        self.db.execute(
            "UPDATE delivery_obligations SET state=?2, last_code=?3, next_attempt_ms=?4, updated_ms=?5
             WHERE obligation_id=?1 AND state IN ('pending','retry_wait')",
            params![
                id,
                state,
                code(reason),
                until_ms.min(now_ms.saturating_add(RETRY_AFTER_MAX_MS)),
                now_ms,
            ],
        )?;
        Ok(())
    }

    /// Earliest time any waiting row becomes due.
    pub(crate) fn next_due_ms(&self) -> rusqlite::Result<Option<i64>> {
        self.db.query_row(
            "SELECT min(next_attempt_ms) FROM delivery_obligations
             WHERE state IN ('pending','retry_wait')",
            [],
            |row| row.get(0),
        )
    }

    /// Replay generations recorded for each message, used to retain send receipts.
    pub(crate) fn replayed(&self) -> rusqlite::Result<Vec<(String, u32)>> {
        self.db
            .prepare(
                "SELECT message_id, generation FROM delivery_obligations WHERE generation > 0",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    }

    pub(crate) fn get(&self, id: &str) -> rusqlite::Result<Option<DeliveryRecord>> {
        find(&self.db, id)
    }

    /// Newest first. Reads one extra row to learn whether an older page exists.
    pub(crate) fn list(
        &self,
        state: Option<DeliveryState>,
        target: Option<&str>,
        before: Option<u64>,
        limit: usize,
    ) -> rusqlite::Result<(Vec<DeliveryRecord>, Option<u64>)> {
        let sql = format!(
            "SELECT {COLUMNS} FROM delivery_obligations WHERE (?1 IS NULL OR state=?1)
             AND (?2 IS NULL OR target=?2) AND (?3 IS NULL OR seq<?3) ORDER BY seq DESC LIMIT ?4"
        );
        let before = before.map(|seq| i64::try_from(seq).unwrap_or(i64::MAX));
        let page = i64::try_from(limit).unwrap_or(i64::MAX).saturating_add(1);
        let mut rows: Vec<DeliveryRecord> = self
            .db
            .prepare(&sql)?
            .query_map(
                params![state.map(DeliveryState::as_str), target, before, page],
                |row| obligation(row).map(|row| row.record),
            )?
            .collect::<Result<_, _>>()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = rows.last().filter(|_| more).map(|row| row.seq);
        Ok((rows, next))
    }

    pub(crate) fn counts(&self) -> rusqlite::Result<DeliveryCounts> {
        let mut statement = self
            .db
            .prepare("SELECT count(*) FROM delivery_obligations WHERE state=?1")?;
        let mut count = |state: DeliveryState| -> rusqlite::Result<Option<u64>> {
            statement
                .query_row([state.as_str()], |row| row.get::<_, i64>(0))
                .map(|n| Some(n.unsigned_abs()))
        };
        Ok(DeliveryCounts {
            pending: count(DeliveryState::Pending)?,
            attempting: count(DeliveryState::Attempting)?,
            retry_wait: count(DeliveryState::RetryWait)?,
            unconfirmed: count(DeliveryState::Unconfirmed)?,
            delivered: count(DeliveryState::Delivered)?,
            dead_letter: count(DeliveryState::DeadLetter)?,
            cancelled: count(DeliveryState::Cancelled)?,
        })
    }
}
