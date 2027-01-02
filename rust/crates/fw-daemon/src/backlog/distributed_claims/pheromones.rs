//! O(1) lazy-decaying repellent pheromones for distributed backlog claim leases.
//!
//! Tracks recent `lease_expired` and `release_rejected` failures keyed by
//! `(ledger_scope, host_or_worker, item_id)` inside a strictly bounded map with
//! deterministic oldest-first eviction so memory never grows unbounded.
//!
//! Decay is computed lazily on read/update with half-life `T_HALF_SECS = 900.0`
//! (15 minutes). Entries that fall below `MIN_STRENGTH = 1e-3` are pruned on
//! touch. Pheromones only affect candidate ordering — they never reject a claim
//! outright, so the sole available candidate is never starved.
#![forbid(unsafe_code)]

use rusqlite::Connection;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, Mutex},
};

/// Exponential decay half-life in seconds (15 minutes).
pub(super) const T_HALF_SECS: f64 = 900.0;
/// Negligible pheromone threshold below which entries are lazily pruned.
pub(super) const MIN_STRENGTH: f64 = 1e-3;
/// Upper bound per key so repeated failures cannot overflow scheduling scores.
pub(super) const MAX_STRENGTH: f64 = 16.0;
/// Strict process-wide entry cap across all ledger scopes.
pub(super) const DEFAULT_MAX_ENTRIES: usize = 2048;
/// Repellent deposit recorded when a lease expires without completing.
pub(super) const LEASE_EXPIRED_DEPOSIT: f64 = 1.0;
/// Repellent deposit recorded when a release request is rejected.
pub(super) const RELEASE_REJECTED_DEPOSIT: f64 = 1.0;
/// Weight applied to host-level pheromone alongside worker-specific pheromone.
pub(super) const HOST_PENALTY_WEIGHT: f64 = 0.25;
/// Multiplier translating pheromone strength into priority-tier score offset.
pub(super) const PENALTY_PRIORITY_WEIGHT: f64 = 2.0;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct PheromoneKey {
    ledger: String,
    agent: String,
    item_id: String,
}

impl PheromoneKey {
    pub(super) fn host(ledger: &str, host: &str, item_id: &str) -> Self {
        Self {
            ledger: ledger.to_owned(),
            agent: format!("host:{host}"),
            item_id: item_id.to_owned(),
        }
    }

    pub(super) fn worker(ledger: &str, host: &str, worker: &str, item_id: &str) -> Self {
        Self {
            ledger: ledger.to_owned(),
            agent: format!("worker:{host}\0{worker}"),
            item_id: item_id.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PheromoneEntry {
    strength: f64,
    updated_at_ms: i64,
    seq: u64,
}

/// Deferred pheromone update emitted inside a SQLite transaction and flushed
/// only after the enclosing transaction commits successfully.
#[derive(Clone, Debug)]
pub(in crate::backlog) struct PheromoneDeposit {
    ledger: String,
    host: Option<String>,
    worker: Option<String>,
    item_id: String,
    amount: f64,
    at_ms: i64,
}

impl PheromoneDeposit {
    pub(super) fn lease_expired(
        ledger: String,
        host: Option<String>,
        worker: Option<String>,
        item_id: String,
        at_ms: i64,
    ) -> Self {
        Self {
            ledger,
            host,
            worker,
            item_id,
            amount: LEASE_EXPIRED_DEPOSIT,
            at_ms,
        }
    }

    pub(super) fn release_rejected(
        ledger: String,
        host: String,
        item_id: String,
        at_ms: i64,
    ) -> Self {
        Self {
            ledger,
            host: Some(host),
            worker: None,
            item_id,
            amount: RELEASE_REJECTED_DEPOSIT,
            at_ms,
        }
    }
}

/// Bounded map with O(1) lazy exponential decay and deterministic oldest-first eviction.
pub(super) struct PheromoneTable {
    max_entries: usize,
    next_seq: u64,
    entries: HashMap<PheromoneKey, PheromoneEntry>,
    order: BTreeMap<(i64, u64), PheromoneKey>,
}

impl PheromoneTable {
    pub(super) fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            next_seq: 0,
            entries: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn remove_key(&mut self, key: &PheromoneKey) {
        if let Some(removed) = self.entries.remove(key) {
            self.order.remove(&(removed.updated_at_ms, removed.seq));
        }
    }

    fn evict_for_insert(&mut self, now_ms: i64) {
        if self.max_entries == 0 {
            return;
        }
        while let Some((_, oldest_key)) = self.order.first_key_value() {
            let expired = self.entries.get(oldest_key).is_none_or(|entry| {
                let elapsed_secs = elapsed_seconds(now_ms, entry.updated_at_ms);
                decay_strength(entry.strength, elapsed_secs) < MIN_STRENGTH
            });
            if expired {
                if let Some((_, key)) = self.order.pop_first() {
                    self.entries.remove(&key);
                }
            } else if self.entries.len() >= self.max_entries {
                if let Some((_, key)) = self.order.pop_first() {
                    self.entries.remove(&key);
                }
                break;
            } else {
                break;
            }
        }
    }

    /// Record a repellent deposit on `key`, lazily decaying any prior strength first.
    pub(super) fn record(&mut self, key: PheromoneKey, delta: f64, now_ms: i64) -> f64 {
        if self.max_entries == 0 || !delta.is_finite() || delta <= 0.0 {
            return 0.0;
        }
        let (base, updated_at_ms) = if let Some(prev) = self.entries.get(&key).copied() {
            let elapsed_secs = elapsed_seconds(now_ms, prev.updated_at_ms);
            let decayed = decay_strength(prev.strength, elapsed_secs);
            self.order.remove(&(prev.updated_at_ms, prev.seq));
            (decayed, now_ms.max(prev.updated_at_ms))
        } else {
            self.evict_for_insert(now_ms);
            (0.0, now_ms)
        };
        let strength = (base + delta).min(MAX_STRENGTH);
        if strength < MIN_STRENGTH {
            self.entries.remove(&key);
            return 0.0;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.order.insert((updated_at_ms, seq), key.clone());
        self.entries.insert(key, PheromoneEntry { strength, updated_at_ms, seq });
        strength
    }

    /// Read the lazily decayed strength for `key` in O(1), pruning if below `MIN_STRENGTH`.
    pub(super) fn strength(&mut self, key: &PheromoneKey, now_ms: i64) -> f64 {
        let Some(entry) = self.entries.get(key).copied() else {
            return 0.0;
        };
        let decayed = decay_strength(entry.strength, elapsed_seconds(now_ms, entry.updated_at_ms));
        if decayed == 0.0 {
            self.remove_key(key);
            return 0.0;
        }
        decayed
    }
}

fn elapsed_seconds(now_ms: i64, updated_at_ms: i64) -> f64 {
    let delta_ms = now_ms.saturating_sub(updated_at_ms).max(0);
    (delta_ms as f64) / 1000.0
}

/// Apply O(1) lazy exponential decay `strength * 0.5^(elapsed_secs / T_HALF_SECS)`.
/// Returns `0.0` for non-positive, non-finite, or negligible (`< MIN_STRENGTH`) values.
pub(super) fn decay_strength(strength: f64, elapsed_secs: f64) -> f64 {
    if !strength.is_finite() || strength <= 0.0 {
        return 0.0;
    }
    let elapsed = if elapsed_secs.is_finite() {
        elapsed_secs.max(0.0)
    } else {
        return 0.0;
    };
    let decayed = strength * 0.5_f64.powf(elapsed / T_HALF_SECS);
    if !decayed.is_finite() || decayed < MIN_STRENGTH {
        0.0
    } else {
        decayed
    }
}

/// Normalize a SQLite connection path so separate databases never collide in memory.
pub(super) fn ledger_scope(conn: &Connection) -> String {
    conn.path().map(normalize_scope_path).unwrap_or_default()
}

fn normalize_scope_path(path: &str) -> String {
    #[cfg(windows)]
    {
        path.replace('\\', "/").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_owned()
    }
}

pub(super) fn priority_rank(priority: &str) -> u8 {
    match priority {
        "P0" => 0,
        "P1" => 1,
        "P2" => 2,
        "P3" => 3,
        _ => 4,
    }
}

/// Lower score is claimed earlier. Active repellent pheromone increases the score
/// without ever making an item unclaimable.
pub(super) fn effective_item_score(priority: &str, penalty: f64) -> f64 {
    let safe_penalty = if penalty.is_finite() { penalty.max(0.0) } else { 0.0 };
    f64::from(priority_rank(priority)) + PENALTY_PRIORITY_WEIGHT * safe_penalty
}

static PHEROMONES: LazyLock<Mutex<PheromoneTable>> =
    LazyLock::new(|| Mutex::new(PheromoneTable::new(DEFAULT_MAX_ENTRIES)));

fn with_table<T>(f: impl FnOnce(&mut PheromoneTable) -> T) -> T {
    let mut guard = PHEROMONES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut guard)
}

/// Flush committed pheromone deposits into the bounded in-memory table.
pub(in crate::backlog) fn flush_deposits(deposits: Vec<PheromoneDeposit>) {
    if deposits.is_empty() {
        return;
    }
    with_table(|table| {
        for deposit in deposits {
            let Some(host) = deposit.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) else {
                continue;
            };
            table.record(
                PheromoneKey::host(&deposit.ledger, host, &deposit.item_id),
                deposit.amount,
                deposit.at_ms,
            );
            if let Some(worker) = deposit.worker.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
                table.record(
                    PheromoneKey::worker(&deposit.ledger, host, worker, &deposit.item_id),
                    deposit.amount,
                    deposit.at_ms,
                );
            }
        }
    });
}

/// Return lazily decayed repellent penalties for `(host, worker)` across `item_ids`
/// in a single mutex acquisition, including uncommitted deposits from the same transaction.
pub(super) fn worker_penalties_with_pending<'a, I>(
    ledger: &str,
    host: &str,
    worker: &str,
    item_ids: I,
    now_ms: i64,
    pending: &[PheromoneDeposit],
) -> Vec<f64>
where
    I: IntoIterator<Item = &'a str>,
{
    let ids: Vec<&'a str> = item_ids.into_iter().collect();
    if ids.is_empty() {
        return Vec::new();
    }
    let mut strengths: Vec<(f64, f64)> = with_table(|table| {
        ids.iter()
            .map(|item_id| {
                (
                    table.strength(&PheromoneKey::host(ledger, host, item_id), now_ms),
                    table.strength(&PheromoneKey::worker(ledger, host, worker, item_id), now_ms),
                )
            })
            .collect()
    });
    if !pending.is_empty() {
        for (item_id, (host_s, worker_s)) in ids.iter().zip(&mut strengths) {
            for deposit in pending {
                if deposit.ledger != ledger || deposit.item_id != *item_id {
                    continue;
                }
                let Some(d_host) = deposit.host.as_deref().map(str::trim).filter(|h| !h.is_empty())
                else {
                    continue;
                };
                if d_host != host {
                    continue;
                }
                let delta = decay_strength(deposit.amount, elapsed_seconds(now_ms, deposit.at_ms));
                *host_s = (*host_s + delta).min(MAX_STRENGTH);
                if deposit.worker.as_deref().map(str::trim) == Some(worker) {
                    *worker_s = (*worker_s + delta).min(MAX_STRENGTH);
                }
            }
        }
    }
    strengths
        .into_iter()
        .map(|(host_s, worker_s)| worker_s + HOST_PENALTY_WEIGHT * host_s)
        .collect()
}

#[cfg(test)]
pub(super) fn worker_penalty(
    ledger: &str,
    host: &str,
    worker: &str,
    item_id: &str,
    now_ms: i64,
) -> f64 {
    worker_penalties_with_pending(ledger, host, worker, [item_id], now_ms, &[])[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_decay_matches_exact_half_life_and_prunes_negligible_entries() {
        assert_eq!(decay_strength(1.0, 0.0), 1.0);
        assert_eq!(decay_strength(1.0, -30.0), 1.0);
        assert_eq!(decay_strength(1.0, 900.0), 0.5);
        assert_eq!(decay_strength(1.0, 1800.0), 0.25);
        assert_eq!(decay_strength(1.0, 9000.0), 0.0);
        assert_eq!(decay_strength(f64::NAN, 0.0), 0.0);
        assert_eq!(decay_strength(1.0, f64::INFINITY), 0.0);

        let mut table = PheromoneTable::new(8);
        let key = PheromoneKey::host("db", "pc-a", "BL-0001");
        assert_eq!(table.record(key.clone(), 1.0, 0), 1.0);
        assert_eq!(table.strength(&key, 900_000), 0.5);
        assert_eq!(table.strength(&key, 1_800_000), 0.25);
        // Reinforce after 15 minutes (0.5 decayed + 1.0 deposit = 1.5).
        assert_eq!(table.record(key.clone(), 1.0, 900_000), 1.5);
        assert_eq!(table.len(), 1);
        // After 11 half-lives (9900s), 1.5 / 2048 < 1e-3 so the entry is lazily pruned.
        assert_eq!(table.strength(&key, 900_000 + 9_900_000), 0.0);
        assert_eq!(table.len(), 0);
    }

    #[test]
    fn bounded_table_evicts_deterministically_and_prefers_expired_entries() {
        let mut table = PheromoneTable::new(2);
        let k1 = PheromoneKey::host("db", "pc-1", "BL-0001");
        let k2 = PheromoneKey::host("db", "pc-2", "BL-0002");
        let k3 = PheromoneKey::host("db", "pc-3", "BL-0003");
        let k4 = PheromoneKey::host("db", "pc-4", "BL-0004");

        table.record(k1.clone(), 1.0, 0);
        table.record(k2.clone(), 1.0, 1_000);
        assert_eq!(table.len(), 2);
        // Inserting k3 while both are live evicts oldest k1.
        table.record(k3.clone(), 1.0, 2_000);
        assert_eq!(table.len(), 2);
        assert_eq!(table.strength(&k1, 2_000), 0.0);
        assert_eq!(table.strength(&k2, 2_000), decay_strength(1.0, 1.0));
        assert_eq!(table.strength(&k3, 2_000), 1.0);

        // Once k2 and k3 decay below MIN_STRENGTH, inserting k4 drops expired entries cleanly.
        table.record(k4.clone(), 1.0, 10_000_000);
        assert_eq!(table.len(), 1);
        assert_eq!(table.strength(&k4, 10_000_000), 1.0);
    }

    #[test]
    fn record_clamps_strength_and_ignores_invalid_deltas() {
        let mut table = PheromoneTable::new(4);
        let key = PheromoneKey::worker("db", "pc-a", "model-x", "BL-0001");
        assert_eq!(table.record(key.clone(), 0.0, 0), 0.0);
        assert_eq!(table.record(key.clone(), -5.0, 0), 0.0);
        assert_eq!(table.record(key.clone(), f64::NAN, 0), 0.0);
        assert_eq!(table.len(), 0);
        assert_eq!(table.record(key.clone(), 100.0, 0), MAX_STRENGTH);
        assert_eq!(table.strength(&key, 0), MAX_STRENGTH);
        // Backwards clock tick must not amplify strength.
        assert_eq!(table.record(key.clone(), 1.0, -5_000), MAX_STRENGTH);
    }

    #[test]
    fn lease_expired_and_release_rejected_deprioritize_without_starving() {
        use super::super::*;
        use crate::storage::tests::TempDir;

        let at = |s: i64| DateTime::from_timestamp(1_700_000_000 + s, 0).unwrap();
        let req = |h: &str, w: &str| json!({"host_id": h, "worker_id": w, "lease_ttl_s": 60});
        let dir = TempDir::new("pheromone-routing");
        let mut db = Ledger::open(dir.path()).unwrap();
        let scope = ledger_scope(&db.0);
        let a = db.upsert(&Entry { repo: "fw".into(), title: "a".into(), priority: Some("P1".into()), ..Default::default() }).unwrap();
        let b = db.upsert(&Entry { repo: "fw".into(), title: "b".into(), priority: Some("P1".into()), ..Default::default() }).unwrap();

        // pc-a / model-a claims `a` and lets its lease expire at t=60.
        assert_eq!(execute(&mut db, Op::Claim, Some(&a), req("pc-a", "model-a"), Caller::Local, &|| at(0)).unwrap().0, 200);
        // Same-call sweep records pheromone on (pc-a, model-a, a) and steers it to `b`.
        let steered = execute(&mut db, Op::ClaimNext, None, req("pc-a", "model-a"), Caller::Local, &|| at(60)).unwrap();
        assert_eq!((steered.0, steered.1["item"]["id"].as_str()), (200, Some(b.as_str())));

        // Verify exact half-life decay and routing preference (model-b < model-a; pc-b == 0.0).
        let t60 = at(60).timestamp_millis();
        assert_eq!(worker_penalty(&scope, "pc-a", "model-a", &a, t60), 1.25);
        assert_eq!(worker_penalty(&scope, "pc-a", "model-a", &a, t60 + 900_000), 0.625);
        assert_eq!(worker_penalty(&scope, "pc-a", "model-a", &a, t60 + 1_800_000), 0.3125);
        assert_eq!(worker_penalty(&scope, "pc-a", "model-b", &a, t60), 0.25);
        assert_eq!(worker_penalty(&scope, "pc-b", "model-b", &a, t60), 0.0);

        // Unpenalized peer pc-b immediately receives `a`.
        let peer_repos = vec!["fw".to_owned()];
        let peer_b = Caller::Peer { host: "pc-b", repos: &peer_repos };
        let claimed_a = execute(&mut db, Op::ClaimNext, None, req("pc-b", "model-b"), peer_b, &|| at(60)).unwrap();
        assert_eq!((claimed_a.0, claimed_a.1["item"]["id"].as_str()), (200, Some(a.as_str())));

        // Rejected release from peer pc-c penalizes pc-c only, never holder pc-a.
        let peer_c = Caller::Peer { host: "pc-c", repos: &peer_repos };
        let rej = execute(&mut db, Op::Release, Some(&b), json!({"lease_id": "bad"}), peer_c, &|| at(61)).unwrap();
        assert_eq!((rej.0, rej.1["error"].as_str()), (409, Some("lease_mismatch")));
        let t61 = at(61).timestamp_millis();
        assert_eq!(worker_penalty(&scope, "pc-c", "w", &b, t61), HOST_PENALTY_WEIGHT);
        assert_eq!(worker_penalty(&scope, "pc-a", "model-a", &b, t61), 0.0);

        // Non-starvation: once `a` is the sole open item, penalized pc-a/model-a still claims it.
        assert_eq!(execute(&mut db, Op::Complete, Some(&b), json!({"lease_id": steered.1["lease_id"]}), Caller::Local, &|| at(62)).unwrap().0, 200);
        assert_eq!(execute(&mut db, Op::Release, Some(&a), json!({"lease_id": claimed_a.1["lease_id"]}), peer_b, &|| at(62)).unwrap().0, 200);
        let fallback = execute(&mut db, Op::ClaimNext, None, req("pc-a", "model-a"), Caller::Local, &|| at(63)).unwrap();
        assert_eq!((fallback.0, fallback.1["item"]["id"].as_str()), (200, Some(a.as_str())));
    }

    #[test]
    fn failed_audit_on_expiry_does_not_deposit_pheromone() {
        use super::super::*;
        use crate::storage::tests::TempDir;

        let dir = TempDir::new("pheromone-rollback");
        let mut db = Ledger::open(dir.path()).unwrap();
        let scope = ledger_scope(&db.0);
        let id = db.upsert(&Entry { repo: "fw".into(), title: "atomic".into(), ..Default::default() }).unwrap();
        let t0 = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        assert_eq!(execute(&mut db, Op::Claim, Some(&id), json!({"host_id": "pc-x", "worker_id": "w-x", "lease_ttl_s": 60}), Caller::Local, &|| t0).unwrap().0, 200);
        db.0.execute("UPDATE backlog_items SET claim_expires_at=1 WHERE id=?", [&id]).unwrap();
        db.0.execute_batch("CREATE TRIGGER fail_ev BEFORE INSERT ON backlog_events BEGIN SELECT RAISE(ABORT,'boom'); END;").unwrap();
        assert!(db.reap_orphans(1).is_err());
        assert_eq!(worker_penalty(&scope, "pc-x", "w-x", &id, t0.timestamp_millis()), 0.0);
    }

    #[test]
    fn rollback_after_sweep_or_local_tick_flushes_zero_pheromones() {
        use super::super::*;
        use crate::{storage::tests::TempDir, threads::ThreadStore};

        let dir = TempDir::new("pheromone-post-commit");
        let store = ThreadStore::open(dir.path()).unwrap();
        let mut db = Ledger::open(dir.path()).unwrap();
        let scope = ledger_scope(&db.0);
        let id_a = db.upsert(&Entry { repo: "fw".into(), title: "sweep-rb-a".into(), ..Default::default() }).unwrap();
        let id_b = db.upsert(&Entry { repo: "fw".into(), title: "sweep-rb-b".into(), ..Default::default() }).unwrap();
        let t0 = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let t1 = DateTime::from_timestamp(1_700_000_120, 0).unwrap();
        let t1_ms = t1.timestamp_millis();

        assert_eq!(execute(&mut db, Op::Claim, Some(&id_a), json!({"host_id": "pc-rb", "worker_id": "w-a", "lease_ttl_s": 60}), Caller::Local, &|| t0).unwrap().0, 200);
        assert_eq!(execute(&mut db, Op::Claim, Some(&id_b), json!({"host_id": "pc-rb", "worker_id": "w-b", "lease_ttl_s": 60}), Caller::Local, &|| t0).unwrap().0, 200);

        // 1) Fallible write failing after `sweep`: transaction rolls back, 0 deposits in memory.
        let mut sweep_deposits = Vec::new();
        let err = db.write(|tx| {
            let _ = sweep(tx, t1, &mut sweep_deposits)?;
            assert_eq!(sweep_deposits.len(), 2);
            assert_eq!(worker_penalty(&scope, "pc-rb", "w-a", &id_a, t1_ms), 0.0);
            Err::<(), _>(Error::Conflict)
        });
        assert!(err.is_err());
        if err.is_ok() {
            flush_deposits(sweep_deposits);
        }
        let active_leases: i64 = db
            .0
            .query_row("SELECT count(*) FROM backlog_items WHERE claim_lease_id IS NOT NULL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(active_leases, 2);
        assert_eq!(worker_penalty(&scope, "pc-rb", "w-a", &id_a, t1_ms), 0.0);
        assert_eq!(worker_penalty(&scope, "pc-rb", "w-b", &id_b, t1_ms), 0.0);

        // 2) Fallible write failing after `local_tick` (and via real `reconcile_refills` caller).
        let mut tick_deposits = Vec::new();
        let tick_err = db.write(|tx| {
            let _ = local_tick(tx, t1, &mut tick_deposits)?;
            assert_eq!(tick_deposits.len(), 2);
            assert_eq!(worker_penalty(&scope, "pc-rb", "w-b", &id_b, t1_ms), 0.0);
            Err::<(), _>(Error::Invalid)
        });
        assert!(tick_err.is_err());
        if tick_err.is_ok() {
            flush_deposits(tick_deposits);
        }
        db.0.execute(
            "INSERT INTO refill_claims(item_id,run_id,claimed_at,owner_pid,epoch,heartbeat_ms)
             VALUES (?1,'bad-run','2026-01-01T00:00:00Z',1,1,1)",
            [&id_a],
        )
        .unwrap();
        assert!(crate::backlog::refill_claims::reconcile_refills(&store).is_err());
        assert_eq!(worker_penalty(&scope, "pc-rb", "w-a", &id_a, t1_ms), 0.0);
        assert_eq!(worker_penalty(&scope, "pc-rb", "w-b", &id_b, t1_ms), 0.0);

        // Once the bad refill row is removed, a committed `sweep_expired` flushes both deposits.
        db.0.execute("DELETE FROM refill_claims", []).unwrap();
        sweep_expired(&mut db, t1).unwrap();
        assert_eq!(worker_penalty(&scope, "pc-rb", "w-a", &id_a, t1_ms), 1.25);
        assert_eq!(worker_penalty(&scope, "pc-rb", "w-b", &id_b, t1_ms), 1.25);
    }

    #[test]
    fn local_rejected_release_does_not_penalize_remote_holder() {
        use super::super::*;
        use crate::storage::tests::TempDir;

        let dir = TempDir::new("pheromone-local-release");
        let mut db = Ledger::open(dir.path()).unwrap();
        let scope = ledger_scope(&db.0);
        let id = db.upsert(&Entry { repo: "fw".into(), title: "remote-held".into(), ..Default::default() }).unwrap();
        let t0 = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let t1 = DateTime::from_timestamp(1_700_000_010, 0).unwrap();

        let peer_repos = vec!["fw".to_owned()];
        let remote_peer = Caller::Peer { host: "pc-remote-holder", repos: &peer_repos };
        let claimed = execute(
            &mut db,
            Op::Claim,
            Some(&id),
            json!({"host_id": "pc-remote-holder", "worker_id": "w-remote", "lease_ttl_s": 120}),
            remote_peer,
            &|| t0,
        )
        .unwrap();
        assert_eq!(claimed.0, 200);

        // Stale local caller attempts release with wrong lease_id -> 409 lease_mismatch.
        let rej = execute(
            &mut db,
            Op::Release,
            Some(&id),
            json!({"lease_id": "stale-local-lease"}),
            Caller::Local,
            &|| t1,
        )
        .unwrap();
        assert_eq!((rej.0, rej.1["error"].as_str()), (409, Some("lease_mismatch")));

        let t1_ms = t1.timestamp_millis();
        assert_eq!(worker_penalty(&scope, "pc-remote-holder", "w-remote", &id, t1_ms), 0.0);
        if let Some(local_host) = sysinfo::System::host_name()
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty())
        {
            assert_ne!(local_host, "pc-remote-holder");
            assert_eq!(worker_penalty(&scope, &local_host, "w-local", &id, t1_ms), HOST_PENALTY_WEIGHT);
        }
    }

    #[test]
    fn normalize_scope_path_lowercases_only_on_windows() {
        #[cfg(windows)]
        assert_eq!(
            normalize_scope_path(r"C:\Temp\CaseCheck\backlog.sqlite3"),
            "c:/temp/casecheck/backlog.sqlite3"
        );
        #[cfg(not(windows))]
        {
            assert_eq!(
                normalize_scope_path("/tmp/CaseCheck/backlog.sqlite3"),
                "/tmp/CaseCheck/backlog.sqlite3"
            );
            assert_ne!(
                normalize_scope_path("/tmp/CaseCheck/backlog.sqlite3"),
                normalize_scope_path("/tmp/casecheck/backlog.sqlite3")
            );
        }
    }

    #[test]
    fn claim_next_ignores_malformed_file_scope_on_unchosen_lower_priority_item() {
        use super::super::*;
        use crate::storage::tests::TempDir;

        let dir = TempDir::new("pheromone-lazy-scope");
        let mut db = Ledger::open(dir.path()).unwrap();
        let high = db
            .upsert(&Entry {
                repo: "fw".into(),
                title: "high".into(),
                priority: Some("P0".into()),
                file_scope: vec!["src/clean.rs".into()],
                ..Default::default()
            })
            .unwrap();
        let low = db
            .upsert(&Entry {
                repo: "fw".into(),
                title: "low-bad-scope".into(),
                priority: Some("P2".into()),
                ..Default::default()
            })
            .unwrap();
        // Valid JSON object satisfies SQLite CHECK(json_valid(file_scope)) while failing Vec<String> parse.
        db.0.execute("UPDATE backlog_items SET file_scope='{}' WHERE id=?", [&low]).unwrap();

        let t0 = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let reply = execute(
            &mut db,
            Op::ClaimNext,
            None,
            json!({"host_id": "pc-a", "worker_id": "w-a", "lease_ttl_s": 60}),
            Caller::Local,
            &|| t0,
        )
        .unwrap();
        assert_eq!((reply.0, reply.1["item"]["id"].as_str()), (200, Some(high.as_str())));
    }
}
