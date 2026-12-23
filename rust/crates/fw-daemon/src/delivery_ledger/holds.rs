//! Authentication and billing holds, plus the loop guard settings stored with them.
use super::{Ledger, code};
use fw_contract::delivery::{DeliveryCode, DeliveryHold, DeliveryHoldReason, LoopGuardSettings};
use rusqlite::{OptionalExtension, params};
use std::path::Path;

/// Hold target that covers every recipient running on the provider.
pub(crate) const ANY_TARGET: &str = "*";

/// One name per provider account, whichever client reports the failure.
pub(crate) fn provider_name(raw: &str) -> String {
    let name = raw.trim().to_ascii_lowercase();
    match name.as_str() {
        "claudeagent" | "claude_code" | "claude-code" | "anthropic" => "claude".into(),
        "agy" | "antigravity" | "google" => "gemini".into(),
        "openai" => "codex".into(),
        _ => name,
    }
}

impl Ledger {
    /// Start a hold. A repeated report never extends one that is still active. A
    /// hold that starts in the future was saved before the clock moved back.
    pub(crate) fn hold(
        &self,
        target: &str,
        provider: &str,
        reason: DeliveryHoldReason,
        duration_ms: i64,
        now_ms: i64,
    ) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO delivery_holds(target, provider, reason, started_ms, until_ms)
             VALUES(?1,?2,?3,?4,?5) ON CONFLICT(target, provider) DO UPDATE
             SET reason=excluded.reason, started_ms=excluded.started_ms, until_ms=excluded.until_ms
             WHERE delivery_holds.until_ms <= excluded.started_ms
                OR delivery_holds.started_ms > excluded.started_ms",
            params![target, provider, reason.as_str(), now_ms, now_ms.saturating_add(duration_ms)],
        )?;
        Ok(())
    }

    /// End a hold and make the deliveries it delayed due now.
    pub(crate) fn clear_hold(
        &mut self,
        target: &str,
        provider: &str,
        now_ms: i64,
    ) -> rusqlite::Result<bool> {
        let tx = self.write()?;
        let cleared = tx.execute(
            "DELETE FROM delivery_holds WHERE target=?1 AND provider=?2",
            params![target, provider],
        )? > 0;
        if cleared {
            tx.execute(
                "UPDATE delivery_obligations SET next_attempt_ms=?2, updated_ms=?2
                 WHERE state='pending' AND last_code=?1",
                params![code(DeliveryCode::AuthHold), now_ms],
            )?;
        }
        tx.commit()?;
        Ok(cleared)
    }

    pub(crate) fn holds(&self, now_ms: i64) -> rusqlite::Result<Vec<DeliveryHold>> {
        self.db
            .prepare(
                "SELECT target, provider, reason, until_ms FROM delivery_holds
                 WHERE until_ms > ?1 AND started_ms <= ?1 ORDER BY target, provider",
            )?
            .query_map([now_ms], |row| {
                let reason: String = row.get(2)?;
                Ok(DeliveryHold {
                    target: row.get(0)?,
                    provider: row.get(1)?,
                    reason: DeliveryHoldReason::parse(&reason)
                        .ok_or_else(|| super::invalid_text(2))?,
                    until_ms: row.get(3)?,
                })
            })?
            .collect()
    }

    fn hold_saved(&self, target: &str, provider: &str) -> rusqlite::Result<bool> {
        self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_holds WHERE target=?1 AND provider=?2)",
            params![target, provider],
            |row| row.get(0),
        )
    }

    /// Latest end among the holds that apply. An unknown provider matches only
    /// holds placed on this exact target.
    pub(crate) fn held_until(
        &self,
        target: &str,
        provider: Option<&str>,
        now_ms: i64,
    ) -> rusqlite::Result<Option<i64>> {
        self.db.query_row(
            "SELECT max(until_ms) FROM delivery_holds WHERE until_ms > ?3 AND started_ms <= ?3 AND (
                (target=?1 AND (?2 IS NULL OR provider=?2)) OR (target='*' AND provider=?2))",
            params![target, provider, now_ms],
            |row| row.get(0),
        )
    }

    pub(crate) fn settings(&self) -> rusqlite::Result<LoopGuardSettings> {
        let stored = self
            .db
            .query_row(
                "SELECT chain_window_s, max_chain_hops, repeat_window_s, max_identical_payloads,
                    auth_hold_s FROM delivery_settings WHERE id=1",
                [],
                |row| {
                    Ok(LoopGuardSettings {
                        chain_window_s: row.get(0)?,
                        max_chain_hops: row.get(1)?,
                        repeat_window_s: row.get(2)?,
                        max_identical_payloads: row.get(3)?,
                        auth_hold_s: row.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(stored.filter(LoopGuardSettings::valid).unwrap_or_default())
    }

    pub(crate) fn save_settings(&self, value: &LoopGuardSettings) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO delivery_settings VALUES(1,?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET
                chain_window_s=excluded.chain_window_s, max_chain_hops=excluded.max_chain_hops,
                repeat_window_s=excluded.repeat_window_s,
                max_identical_payloads=excluded.max_identical_payloads,
                auth_hold_s=excluded.auth_hold_s",
            params![
                value.chain_window_s,
                value.max_chain_hops,
                value.repeat_window_s,
                value.max_identical_payloads,
                value.auth_hold_s,
            ],
        )?;
        Ok(())
    }
}

/// Settings in effect. Defaults apply when the ledger is missing or unreadable.
pub(crate) fn settings_or_default(dir: Option<&Path>) -> LoopGuardSettings {
    dir.and_then(|dir| Ledger::open_existing(dir).ok().flatten())
        .and_then(|ledger| ledger.settings().ok())
        .unwrap_or_default()
}

/// Holds in effect. A ledger that was never created has none.
pub(crate) fn active_holds(dir: &Path, now_ms: i64) -> rusqlite::Result<Vec<DeliveryHold>> {
    Ledger::open_existing(dir)?.map_or(Ok(Vec::new()), |ledger| ledger.holds(now_ms))
}

/// Record whether a provider accepted this machine's credentials or billing.
/// Delivery to `target` waits while a failure stands. Server errors, timeouts
/// and rate limits must never be passed here.
pub(crate) fn report(
    dir: &Path,
    target: &str,
    provider: &str,
    failure: Option<DeliveryHoldReason>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let provider = provider_name(provider);
    if let Some(reason) = failure {
        let ledger = Ledger::open(dir)?;
        let duration = i64::from(ledger.settings()?.auth_hold_s) * 1000;
        return ledger.hold(target, &provider, reason, duration, now_ms);
    }
    // Most successful runs have nothing to clear. Skip the write lock.
    if let Some(mut ledger) = Ledger::open_existing(dir)?
        && ledger.hold_saved(target, &provider)?
    {
        ledger.clear_hold(target, &provider, now_ms)?;
    }
    Ok(())
}
