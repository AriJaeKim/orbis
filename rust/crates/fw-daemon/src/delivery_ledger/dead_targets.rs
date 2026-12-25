//! Targets whose T3 thread or project was positively read as archived or deleted.
use super::{Ledger, TARGET_RECHECK_MS, code, parse_code};
use fw_contract::delivery::{DeadTarget, DeliveryCode};
use rusqlite::{OptionalExtension, params};

impl Ledger {
    /// Whether the target is known dead and was checked too recently to look again.
    pub(crate) fn dead_target_recheck(
        &self,
        target: &str,
        now_ms: i64,
    ) -> rusqlite::Result<Option<(DeliveryCode, bool)>> {
        self.db
            .query_row(
                "SELECT code, last_checked_ms FROM dead_targets WHERE target=?1",
                [target],
                |row| {
                    let checked: i64 = row.get(1)?;
                    let due = now_ms.saturating_sub(checked) >= TARGET_RECHECK_MS || checked > now_ms;
                    Ok((parse_code(&row.get::<_, String>(0)?, 0)?, due))
                },
            )
            .optional()
    }

    pub(crate) fn record_dead_target(
        &self,
        target: &str,
        reason: DeliveryCode,
        now_ms: i64,
    ) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO dead_targets(target, code, first_seen_ms, last_checked_ms)
             VALUES(?1,?2,?3,?3) ON CONFLICT(target) DO UPDATE
             SET code=excluded.code, last_checked_ms=excluded.last_checked_ms",
            params![target, code(reason), now_ms],
        )?;
        Ok(())
    }

    pub(crate) fn dead_targets(&self) -> rusqlite::Result<Vec<DeadTarget>> {
        self.db
            .prepare(
                "SELECT target, code, first_seen_ms, last_checked_ms FROM dead_targets
                 ORDER BY first_seen_ms DESC, target",
            )?
            .query_map([], |row| {
                Ok(DeadTarget {
                    target: row.get(0)?,
                    code: parse_code(&row.get::<_, String>(1)?, 1)?,
                    first_seen_ms: row.get(2)?,
                    last_checked_ms: row.get(3)?,
                })
            })?
            .collect()
    }

    /// Forget one or every dead target and make its waiting deliveries due now.
    pub(crate) fn clear_dead_targets(
        &mut self,
        target: Option<&str>,
        now_ms: i64,
    ) -> rusqlite::Result<u64> {
        let tx = self.write()?;
        tx.execute(
            "UPDATE delivery_obligations SET next_attempt_ms=?2, updated_ms=?2
             WHERE state IN ('pending','retry_wait') AND target IN
                (SELECT target FROM dead_targets WHERE ?1 IS NULL OR target=?1)",
            params![target, now_ms],
        )?;
        let cleared = tx.execute(
            "DELETE FROM dead_targets WHERE ?1 IS NULL OR target=?1",
            params![target],
        )?;
        tx.commit()?;
        Ok(cleared as u64)
    }
}
