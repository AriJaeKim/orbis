//! An empty queue has one possible assignment list, independent of clock,
//! provider, peer, occupancy and host readings. Never memoize a nonempty
//! queue: even a previously rejected task may become runnable without a write.
use super::*;
use fw_core::slot_refill::RefillAssignment;
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

const VALIDATE_EVERY: Duration = Duration::from_secs(60);

pub(super) fn conflict_keys(db: &Connection) -> Option<BTreeSet<String>> {
    let mut keys = db
        .prepare(
            "SELECT DISTINCT worktree FROM backlog_items
        WHERE status='in_progress' AND worktree IS NOT NULL LIMIT ?",
        )
        .ok()?;
    let keys: BTreeSet<String> = keys
        .query_map([(MAX_KEYS + 1) as i64], |r| r.get(0))
        .ok()?
        .collect::<rusqlite::Result<_>>()
        .ok()?;
    (keys.len() <= MAX_KEYS).then_some(keys)
}

// The exact sorted key set is a collision-free fingerprint for an idle input.
// A nonempty todo index or an unreadable ledger never produces a fingerprint.
fn fingerprint(dir: &Path) -> Option<BTreeSet<String>> {
    let Some(mut db) = open_backlog(dir)? else {
        return Some(Default::default());
    };
    let tx = db.transaction().ok()?;
    if tx
        .prepare(
            "SELECT 1 FROM backlog_items WHERE status='todo'
            AND terminal_receipt_json IS NULL LIMIT 1",
        )
        .ok()?
        .exists([])
        .ok()?
    {
        return None;
    }
    conflict_keys(&tx)?
        .iter()
        .map(|key| normalize_conflict_key(key))
        .collect()
}

#[derive(Default)]
pub(super) struct IdlePlan {
    validated: Option<(BTreeSet<String>, Instant, usize)>,
    diverged_at: Option<Instant>,
    probe: Option<BTreeSet<String>>,
    hit: bool,
    disabled: bool,
    #[cfg(test)]
    stale_probe: bool,
    #[cfg(test)]
    pub(super) hits: usize,
    #[cfg(test)]
    pub(super) validations: usize,
}

impl IdlePlan {
    // A missing meter or unreadable queue may abort before plan(). Keep the
    // backoff and disable state even if the in-flight probe is discarded.
    pub(super) fn take_for_tick(&mut self) -> Self {
        let fallback = Self {
            disabled: self.disabled,
            diverged_at: self.diverged_at,
            ..Default::default()
        };
        std::mem::replace(self, fallback)
    }

    pub(super) fn probe(&mut self, dir: &Path, input: &mut Input) -> bool {
        self.hit = false;
        if self.disabled
            || self
                .diverged_at
                .is_some_and(|at| at.elapsed() < VALIDATE_EVERY)
        {
            return false;
        }
        self.probe = fingerprint(dir);
        #[cfg(test)]
        if self.stale_probe {
            self.probe = Some(Default::default());
        }
        if let Some(keys) = &self.probe
            && let Some((saved, at, heavy)) = &self.validated
            && keys == saved
            && at.elapsed() < VALIDATE_EVERY
        {
            input.snapshot.active_conflict_keys.clone_from(keys);
            // No candidate can use this count. Refresh the process census
            // on validation and before planning any nonempty queue.
            input.snapshot.active_heavy_local = *heavy;
            self.hit = true;
        }
        self.hit
    }

    pub(super) fn plan(
        &mut self,
        policy: &SlotRefillPolicy,
        snapshot: &SlotSnapshot,
        candidates: &[RefillCandidate],
        empty: bool,
    ) -> Vec<RefillAssignment> {
        let probe = self.probe.take();
        if std::mem::take(&mut self.hit) && candidates.is_empty() && empty {
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return Vec::new();
        }
        let full = plan_refills(policy, snapshot, candidates).assignments;
        self.validated = None;
        if let Some(keys) = probe {
            #[cfg(test)]
            {
                self.validations += 1;
            }
            if empty
                && candidates.is_empty()
                && full.is_empty()
                && snapshot.active_conflict_keys == keys
            {
                self.diverged_at = None;
                self.validated = Some((keys, Instant::now(), snapshot.active_heavy_local));
            } else {
                // One enqueue between probe and scan can race validation.
                // Use full plans for a period, then require a clean validation.
                self.disabled = self.diverged_at.replace(Instant::now()).is_some();
                eprintln!("refill idle validation diverged; using full scans");
            }
        }
        full
    }
}

#[cfg(test)]
#[path = "slot_refill_fingerprint_tests.rs"]
mod tests;
