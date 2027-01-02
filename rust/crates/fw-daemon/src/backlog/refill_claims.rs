//! A claim belongs to one queue revision and one random launch epoch.
//! Never take capacity back from a live child, even after its owner exits.
use super::*;
use crate::{
    execution_journal::Owner,
    threads::{DelegateState, StoreError, ThreadStore},
};
use fw_core::storage::{process_dead, process_start_time_s, start_time_mismatch};
use std::{collections::HashSet, io};

fn start_time(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<u64>> {
    row.get::<_, Option<i64>>(index)?
        .map(|value| {
            u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
        })
        .transpose()
}

#[cfg(test)]
mod tests;

const UNSTARTED_CLAIM_TIMEOUT_MS: i64 = 120_000;
const WORKER_EXIT_GRACE_MS: i64 = 30_000;

struct Claim {
    launching: bool,
    item: String,
    run: String,
    stamp: String,
    owner: Owner,
    worker: Option<u32>,
    worker_start: Option<u64>,
    dead_since: Option<i64>,
}

// Persist before spawn, including for CLIs like agy that receive the prompt
// in argv. A crash before the PID write is an ambiguous submission.
pub(crate) fn begin_refill_launch(dir: &Path, id: &str) -> io::Result<()> {
    let changed = Ledger::open(dir)
        .and_then(|mut ledger| {
            ledger.write(|tx| {
                Ok(tx.execute(
                    "INSERT INTO refill_launching(run_id) SELECT run_id FROM refill_claims
                 WHERE run_id=? AND owner_pid=? AND worker_pid IS NULL",
                    params![id, std::process::id()],
                )?)
            })
        })
        .map_err(|_| io::Error::other("refill launch reservation failed"))?;
    if changed != 1 {
        return Err(io::Error::other("refill ownership lost"));
    }
    Ok(())
}

pub(crate) fn record_refill_worker(dir: &Path, id: &str, pid: u32) -> io::Result<()> {
    let mut ledger =
        Ledger::open(dir).map_err(|_| io::Error::other("refill ledger unavailable"))?;
    let mut deposits = Vec::new();
    let changed = ledger
        .write(|tx| {
            let now = distributed_claims::local_tick(tx, Utc::now(), &mut deposits)?;
            Ok(tx.execute(
                "UPDATE refill_claims SET worker_pid=?, worker_start=?, heartbeat_ms=?
         WHERE run_id=? AND owner_pid=? AND worker_pid IS NULL",
                params![
                    pid,
                    process_start_time_s(pid)
                        .map(i64::try_from)
                        .transpose()
                        .map_err(|_| Error::Invalid)?,
                    now.timestamp_millis(),
                    id,
                    std::process::id()
                ],
            )?)
        })
        .map_err(|_| io::Error::other("refill worker registration failed"))?;
    distributed_claims::flush_deposits(deposits);
    if changed != 1 {
        return Err(io::Error::other("refill ownership lost"));
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Recovery {
    pub live: HashSet<String>,
    pub interrupted: bool,
}

/// Whether [`reconcile_refills`] has anything to do: a durable claim, or an automatic
/// claim whose row is gone (see [`reconcile_orphans`]). Read-only, so idle ticks stay cheap.
pub(crate) fn has_refill_work(dir: &Path) -> io::Result<bool> {
    let conn = match Ledger::open_readonly(dir, 50) {
        Ok(conn) => conn,
        Err(Error::Missing) => return Ok(false),
        Err(_) => return Err(io::Error::other("refill ledger unavailable")),
    };
    let probe = |sql| conn.query_row(sql, [], |row| row.get::<_, bool>(0));
    // A ledger from before this table has no claims. The next writable open adds it.
    (|| {
        Ok::<_, rusqlite::Error>(
            probe(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                 WHERE type='table' AND name='refill_claims')",
            )? && probe(
                "SELECT EXISTS(SELECT 1 FROM refill_claims)
                 OR EXISTS(SELECT 1 FROM backlog_items b WHERE status='in_progress'
                    AND terminal_receipt_json IS NULL
                    AND EXISTS(SELECT 1 FROM backlog_events e WHERE e.item_id=b.id
                        AND e.at=b.updated_at AND e.event_kind='auto_refill_claimed'))",
            )?,
        )
    })()
    .map_err(|_| io::Error::other("refill claim probe failed"))
}

pub(crate) fn reconcile_refills(store: &ThreadStore) -> io::Result<Recovery> {
    let dir = store.state_dir();
    if !has_refill_work(dir)? {
        return Ok(Recovery::default());
    }
    Ledger::open(dir)
        .and_then(|mut ledger| reconcile_at(&mut ledger, store, Utc::now()))
        .map_err(|_| io::Error::other("refill claim recovery failed"))
}

fn reconcile_at(ledger: &mut Ledger, store: &ThreadStore, now: DateTime<Utc>) -> Result<Recovery> {
    let mut deposits = Vec::new();
    let recovery = ledger.write(|tx| reconcile(tx, store, now, &mut deposits))?;
    distributed_claims::flush_deposits(deposits);
    Ok(recovery)
}

fn reconcile(
    tx: &Transaction,
    store: &ThreadStore,
    now: DateTime<Utc>,
    deposits: &mut Vec<distributed_claims::PheromoneDeposit>,
) -> Result<Recovery> {
    let now = distributed_claims::local_tick(tx, now, deposits)?;
    let mut recovery = Recovery::default();
    let mut statement = tx.prepare(
        "SELECT item_id,run_id,claimed_at,owner_pid,owner_start,epoch,heartbeat_ms,
        worker_pid,worker_start,dead_since_ms,
        run_id IN (SELECT run_id FROM refill_launching) FROM refill_claims",
    )?;
    let claims = statement
        .query_map([], |row| {
            Ok(Claim {
                item: row.get(0)?,
                run: row.get(1)?,
                stamp: row.get(2)?,
                owner: Owner {
                    pid: row.get(3)?,
                    start_s: start_time(row, 4)?,
                    epoch: row.get(5)?,
                    heartbeat_ms: row.get(6)?,
                },
                worker: row.get(7)?,
                worker_start: start_time(row, 8)?,
                dead_since: row.get(9)?,
                launching: row.get(10)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for claim in claims {
        if claim.run != format!("refill-{}-{}", claim.item, claim.owner.epoch)
            || crate::threads::validate_id(&claim.run).is_err()
            || claim.owner.pid == 0
            || claim.worker == Some(0)
            || claim.owner.heartbeat_ms <= 0
            || DateTime::parse_from_rfc3339(&claim.stamp).is_err()
        {
            return Err(Error::Invalid);
        }
        let owner_dead = claim.owner.gone();
        let worker_dead = claim.worker.map(|pid| {
            process_dead(pid) || start_time_mismatch(claim.worker_start, process_start_time_s(pid))
        });
        let run = match store.get_delegate(&claim.run) {
            Ok(r) => Some(r),
            Err(StoreError::NotFound(_)) => None,
            Err(_) => return Err(Error::Unavailable),
        };
        let terminal = run.as_ref().filter(|r| r.state.is_terminal());
        let time = now.timestamp_millis();
        // The normal waiter needs time to commit the result after process exit.
        let grace = claim
            .dead_since
            .is_none_or(|at| time.saturating_sub(at) < WORKER_EXIT_GRACE_MS);
        let unstarted = worker_dead.is_none()
            && time.saturating_sub(claim.owner.heartbeat_ms) < UNSTARTED_CLAIM_TIMEOUT_MS;
        if worker_dead == Some(false)
            || terminal.is_none()
                && !owner_dead
                && (unstarted || worker_dead == Some(true) && grace)
        {
            recovery.live.insert(claim.run.clone());
            if worker_dead.is_none() {
                continue; // Only a registered worker can renew a claim.
            }
            let dead_since =
                (worker_dead == Some(true)).then_some(claim.dead_since.unwrap_or(time));
            tx.execute(
                "UPDATE refill_claims SET heartbeat_ms=?,dead_since_ms=? WHERE run_id=?",
                params![time, dead_since, claim.run],
            )?;
            continue;
        }
        if run.is_some() && terminal.is_none() {
            recovery.interrupted = true;
            store
                .transition_delegate(
                    &claim.run,
                    DelegateState::Failed,
                    Some("Refill worker interrupted; outcome unknown".into()),
                    now,
                )
                .map_err(|_| Error::Unavailable)?;
        }
        // A completed/cancelled worker never authorizes another launch. A
        // changed stamp means the operator or another workflow owns the row.
        let at = now.to_rfc3339();
        let ambiguous = claim.launching && claim.worker.is_none();
        let (status, kind) = match terminal.map(|r| r.state) {
            Some(DelegateState::Completed | DelegateState::NoChange) => {
                ("in_review", "auto_refill_completed")
            }
            Some(DelegateState::Cancelled) => ("blocked", "auto_refill_cancelled"),
            Some(DelegateState::Blocked | DelegateState::Continued) => ("blocked", "auto_refill_blocked"),
            _ if ambiguous => ("blocked", "auto_refill_uncertain"),
            _ => ("todo", "auto_refill_recovered"),
        };
        if tx.execute(
            "UPDATE backlog_items SET status=?,updated_at=?,claim_fence_epoch=claim_fence_epoch+?
             WHERE id=? AND status='in_progress' AND updated_at=? AND terminal_receipt_json IS NULL",
            params![status, at, kind == "auto_refill_recovered", claim.item, claim.stamp],
        )? == 1
        {
            event(tx, &claim.item, &at, kind)?;
        }
        tx.execute(
            "DELETE FROM refill_claims WHERE run_id=? AND epoch=?",
            params![claim.run, claim.owner.epoch],
        )?;
    }
    reconcile_orphans(tx, store, &now.to_rfc3339())?;
    Ok(recovery)
}

// Only the exact revision written by an automatic claim belongs to recovery.
// Manual in-progress rows and subsequent operator edits keep their ownership.
fn reconcile_orphans(tx: &Transaction, store: &ThreadStore, at: &str) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT id FROM backlog_items b WHERE status='in_progress'
         AND terminal_receipt_json IS NULL
         AND NOT EXISTS (SELECT 1 FROM refill_claims WHERE item_id=b.id)
         AND EXISTS (SELECT 1 FROM backlog_events WHERE item_id=b.id
                     AND at=b.updated_at AND event_kind='auto_refill_claimed')",
    )?;
    let mut orphans = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    if orphans.is_empty() {
        return Ok(());
    }
    store
        .all_delegates(
            || true,
            |run| {
                if !run.state.is_terminal()
                    && let Some(id) = run.id.strip_prefix("refill-")
                {
                    // IDs are BL-<sequence>, optionally followed by a launch epoch.
                    let end = id
                        .match_indices('-')
                        .nth(1)
                        .map_or(id.len(), |(pos, _)| pos);
                    orphans.remove(&id[..end]);
                }
                true
            },
        )
        .map_err(|_| Error::Unavailable)?;
    for id in orphans {
        tx.execute(
            "UPDATE backlog_items SET status='blocked', updated_at=?, claim_fence_epoch=claim_fence_epoch+1 WHERE id=?",
            params![at, id],
        )?;
        event(tx, &id, at, "auto_refill_orphaned")?;
    }
    Ok(())
}
