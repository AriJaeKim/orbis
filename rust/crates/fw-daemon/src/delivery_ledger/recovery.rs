//! Claims left behind by a worker that stopped before it recorded an outcome.
use super::{Ledger, code};
use crate::execution_journal::Owner;
use fw_contract::delivery::DeliveryCode;
use rusqlite::params;

impl Ledger {
    /// Return abandoned claims to the queue as probes. A probe may only look up
    /// the original send receipt, so recovery can never send a message twice.
    ///
    /// One delivery worker runs per process. A claim with this process's identity
    /// but another epoch therefore belongs to a worker that already ended.
    pub(crate) fn recover(&mut self, me: &Owner, now_ms: i64) -> rusqlite::Result<usize> {
        let claims: Vec<(String, Owner)> = self
            .db
            .prepare(
                "SELECT obligation_id, owner_pid, owner_start_s, owner_epoch, owner_heartbeat_ms
                 FROM delivery_obligations WHERE state='attempting'",
            )?
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    Owner {
                        pid: row.get(1)?,
                        start_s: row.get::<_, Option<i64>>(2)?.and_then(|s| u64::try_from(s).ok()),
                        epoch: row.get(3)?,
                        heartbeat_ms: row.get(4)?,
                    },
                ))
            })?
            .collect::<Result<_, _>>()?;
        let mut recovered = 0;
        for (id, owner) in claims {
            let ended_here =
                owner.pid == me.pid && owner.start_s == me.start_s && owner.epoch != me.epoch;
            if !ended_here && !owner.gone() {
                continue;
            }
            // The owner columns prove nobody else recovered or settled the row since.
            recovered += self.db.execute(
                "UPDATE delivery_obligations SET state='retry_wait', probe=1, last_code=?4,
                    attempts=max(attempts-1,0), next_attempt_ms=?5, updated_ms=?5, owner_pid=NULL,
                    owner_start_s=NULL, owner_epoch=NULL, owner_heartbeat_ms=NULL
                 WHERE obligation_id=?1 AND owner_pid=?2 AND owner_epoch=?3 AND state='attempting'",
                params![id, owner.pid, owner.epoch, code(DeliveryCode::OwnerLost), now_ms],
            )?;
        }
        Ok(recovered)
    }
}
