//! A claim belongs to one queue revision and one random launch epoch.
//! Never take capacity back from a live child, even after its owner exits.
use super::*;
use crate::{
    execution_journal::Owner,
    threads::{DelegateState, StoreError, ThreadStore},
};
use fw_core::storage::{LOCK_STALE, process_dead, process_start_time_s, start_time_mismatch};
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

struct Claim {
    item: String,
    run: String,
    stamp: String,
    owner: Owner,
    worker: Option<u32>,
    worker_start: Option<u64>,
    dead_since: Option<i64>,
}

pub(crate) fn record_refill_worker(dir: &Path, id: &str, pid: u32) -> io::Result<()> {
    let mut ledger =
        Ledger::open(dir).map_err(|_| io::Error::other("refill ledger unavailable"))?;
    let changed = ledger
        .write(|tx| {
            Ok(tx.execute(
                "UPDATE refill_claims SET worker_pid=?, worker_start=?, heartbeat_ms=?
         WHERE run_id=? AND owner_pid=? AND worker_pid IS NULL",
                params![
                    pid,
                    process_start_time_s(pid)
                        .map(i64::try_from)
                        .transpose()
                        .map_err(|_| Error::Invalid)?,
                    Utc::now().timestamp_millis(),
                    id,
                    std::process::id()
                ],
            )?)
        })
        .map_err(|_| io::Error::other("refill worker registration failed"))?;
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

pub(crate) fn reconcile_refills(store: &ThreadStore) -> io::Result<Recovery> {
    let dir = store.state_dir();
    if !crate::storage::regular_exists_no_follow(&dir.join("backlog.sqlite3"))? {
        return Ok(Recovery::default());
    }
    Ledger::open(dir)
        .and_then(|mut ledger| ledger.write(|tx| reconcile(tx, store, Utc::now())))
        .map_err(|_| io::Error::other("refill claim recovery failed"))
}

fn reconcile(tx: &Transaction, store: &ThreadStore, now: DateTime<Utc>) -> Result<Recovery> {
    let mut recovery = Recovery::default();
    let mut statement = tx.prepare(
        "SELECT item_id,run_id,claimed_at,owner_pid,owner_start,epoch,heartbeat_ms,
        worker_pid,worker_start,dead_since_ms FROM refill_claims",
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
            .is_none_or(|at| time.saturating_sub(at) < LOCK_STALE.as_millis() as i64);
        if worker_dead == Some(false)
            || terminal.is_none() && !owner_dead && (worker_dead.is_none() || grace)
        {
            recovery.live.insert(claim.run.clone());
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
        let retry = terminal.is_none_or(|r| r.state == DelegateState::Failed);
        let at = now.to_rfc3339();
        if retry && tx.execute(
            "UPDATE backlog_items SET status='todo',updated_at=? WHERE id=? AND status='in_progress'
             AND updated_at=? AND terminal_receipt_json IS NULL",params![at,claim.item,claim.stamp])?==1 {
            event(tx,&claim.item,&at,"auto_refill_recovered")?;
        }
        tx.execute(
            "DELETE FROM refill_claims WHERE run_id=? AND epoch=?",
            params![claim.run, claim.owner.epoch],
        )?;
    }
    Ok(recovery)
}
