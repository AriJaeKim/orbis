//! Claim transitions under the failover lease (`backlog_main = lease_leader`).
//!
//! In order: refuse a stale leader term, send anything successors have not
//! confirmed, apply what an earlier leader replicated, run the ordinary claim
//! operation, and replicate its result before reporting success.
use super::distributed_claims::{self, Caller, Op};
use super::*;
use crate::failover_leases::backlog_log::{ClaimRecord, Leadership};
use crate::workload_balancer::WorkloadBalancer;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

type Reply = (u16, Value);

fn refusal(code: &str) -> Reply {
    (503, json!({"error": {"code": code}}))
}

pub(super) fn execute(
    balancer: &WorkloadBalancer, op: Op, id: Option<&str>, mut request: Value, caller: Caller,
    clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<Reply> {
    // New items are not replicated, so a successor could not honor claims on them.
    if op == Op::SplitSlice {
        return Ok((409, json!({"error": "unsupported_by_lease_leader"})));
    }
    let _one = balancer.claim_ops().ok_or(Error::Unavailable)?;
    let Some(lead) = balancer.leadership() else {
        return Ok(refusal("lease_fenced"));
    };
    fencing::check_leader(&mut request, lead.term)?;
    let shared = Ledger::shared(balancer.state_dir())?;
    if !flush(balancer, &shared, &lead, clock)? {
        return Ok(refusal("replication_unconfirmed"));
    }
    // The flush may have added records, so read them again.
    let Some(lead) = balancer.leadership().filter(|next| next.term == lead.term) else {
        return Ok(refusal("lease_fenced"));
    };
    if !with(&shared, |tx| adopt(tx, &lead, clock))? {
        return Ok(refusal("leader_ledger_diverged"));
    }
    let node = match caller {
        Caller::Local => Some(lead.node_id.clone()),
        Caller::Peer { host, .. } => lead.peers.get(host).cloned(),
    };
    let (status, mut body) = distributed_claims::execute(&*shared, op, id, request, caller, clock)?;
    if status != 200 {
        return Ok((status, body));
    }
    let item = id.or_else(|| body["item"]["id"].as_str()).ok_or(Error::Unavailable)?.to_owned();
    let claimed = matches!(op, Op::Claim | Op::ClaimNext);
    with(&shared, |tx| stage(tx, &item, lead.term, node.filter(|_| claimed)))?;
    if !flush(balancer, &shared, &lead, clock)? {
        return Ok(refusal("replication_unconfirmed"));
    }
    body["leader_epoch"] = json!(lead.term);
    Ok((status, body))
}

fn with<T>(shared: &Mutex<Ledger>, action: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
    shared.lock().map_err(|_| Error::Unavailable)?.write(action)
}

/// Marks a transition as not yet confirmed. `node` is set only for a new claim.
fn stage(tx: &Transaction, id: &str, term: u64, node: Option<String>) -> Result<()> {
    let term = i64::try_from(term).map_err(|_| Error::Unavailable)?;
    tx.execute(
        "INSERT INTO replicated_claims(item_id,term,rev,node,acked) VALUES(?1,?2,0,?3,0)
         ON CONFLICT(item_id) DO UPDATE SET term=?2,node=coalesce(?3,node),acked=0",
        params![id, term, node],
    )?;
    Ok(())
}

fn digest(repo: &str, title: &str) -> String {
    let digest = Sha256::new().chain_update(repo).chain_update([0]).chain_update(title).finalize();
    hex::encode(&digest[..8])
}

fn record(tx: &Transaction, id: &str, now: i64) -> Result<ClaimRecord> {
    Ok(tx.query_row(
        "SELECT repo,title,status,claim_worker_id,claim_lease_id,claim_expires_at,claim_pr_url,
         terminal_receipt_json,claim_fence_epoch FROM backlog_items WHERE id=?",
        [id],
        |r| {
            Ok(ClaimRecord {
                item: digest(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?),
                status: r.get(2)?,
                worker: r.get(3)?,
                lease_id: r.get(4)?,
                ttl_ms: r.get::<_, Option<i64>>(5)?.map(|end| end.saturating_sub(now).max(0)),
                pr_url: r.get(6)?,
                receipt: r.get(7)?,
                fence: r.get(8)?,
                ..ClaimRecord::default()
            })
        },
    )?)
}

/// Replicates unconfirmed transitions of this term. `false` if successors did not all store them.
fn flush(
    balancer: &WorkloadBalancer, shared: &Mutex<Ledger>, lead: &Leadership,
    clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<bool> {
    let records = with(shared, |tx| {
        let now = distributed_claims::sweep(tx, clock())?.timestamp_millis();
        let pending = tx
            .prepare("SELECT item_id,term,rev,node FROM replicated_claims WHERE acked=0")?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<String>>(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut records = BTreeMap::new();
        for (id, term, rev, node) in pending {
            // Another term began first. Take whatever the group agreed on instead.
            if term.unsigned_abs() != lead.term {
                tx.execute("DELETE FROM replicated_claims WHERE item_id=?", [&id])?;
                continue;
            }
            let kept = lead.items.get(&id).map_or(0, |r| r.rev);
            let rev = rev.unsigned_abs().max(kept) + 1;
            tx.execute(
                "UPDATE replicated_claims SET rev=? WHERE item_id=?",
                params![i64::try_from(rev).map_err(|_| Error::Unavailable)?, id],
            )?;
            let mut next = record(tx, &id, now)?;
            (next.term, next.rev) = (lead.term, rev);
            next.node = node.filter(|_| next.lease_id.is_some());
            records.insert(id, next);
        }
        Ok(records)
    })?;
    if records.is_empty() {
        return Ok(true);
    }
    let sent: Vec<String> = records.keys().cloned().collect();
    if balancer.publish_claims(records).is_err() {
        return Ok(false);
    }
    with(shared, |tx| {
        for id in &sent {
            tx.execute("UPDATE replicated_claims SET acked=1 WHERE item_id=?", [id])?;
        }
        Ok(true)
    })
}

/// Applies records newer than what this ledger holds. `false`, changing nothing
/// from the log, if an ID names a different item here or none at all.
fn adopt(tx: &Transaction, lead: &Leadership, clock: &dyn Fn() -> DateTime<Utc>) -> Result<bool> {
    let now = distributed_claims::sweep(tx, clock())?;
    let mut newer = Vec::new();
    for (id, next) in &lead.items {
        let applied = tx
            .query_row("SELECT term,rev FROM replicated_claims WHERE item_id=?", [id], |r| {
                Ok((r.get::<_, i64>(0)?.unsigned_abs(), r.get::<_, i64>(1)?.unsigned_abs()))
            })
            .optional()?;
        if applied.is_some_and(|applied| applied >= next.version()) {
            continue;
        }
        let local = tx
            .query_row(
                "SELECT repo,title,terminal_receipt_json IS NOT NULL FROM backlog_items WHERE id=?",
                [id],
                |r| Ok((digest(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?), r.get::<_, bool>(2)?)),
            )
            .optional()?;
        match local {
            Some((item, terminal)) if item == next.item => newer.push((id, next, terminal)),
            _ => {
                eprintln!("fw-daemon: backlog item {id} differs from the lease leader's log");
                return Ok(false);
            }
        }
    }
    let stamp = now.to_rfc3339();
    for (id, next, terminal) in newer {
        // A closed item never reopens.
        if !terminal {
            let held = next.lease_id.is_some();
            let host = next.node.as_ref().map(|node| {
                if *node == lead.node_id {
                    sysinfo::System::host_name().unwrap_or_else(|| node.clone())
                } else {
                    let linked = lead.peers.iter().find(|(_, id)| *id == node);
                    linked.map_or_else(|| node.clone(), |(name, _)| name.clone())
                }
            });
            let expires = next.ttl_ms.map(|ttl| now.timestamp_millis().saturating_add(ttl));
            tx.execute(
                "UPDATE backlog_items SET status=CASE WHEN ?1 OR status='in_progress' THEN ?2 ELSE status END,
                 claim_owner_host=?3,claim_worker_id=?4,claim_lease_id=?5,claim_expires_at=?6,claim_pr_url=?7,
                 terminal_receipt_json=?8,claim_fence_epoch=?9,updated_at=?10 WHERE id=?11",
                params![
                    held || next.receipt.is_some(), next.status, host.filter(|_| held), next.worker,
                    next.lease_id, expires, next.pr_url, next.receipt, next.fence, stamp, id
                ],
            )?;
            event(tx, id, &stamp, "lease_adopted")?;
        }
        let version = |n: u64| i64::try_from(n).map_err(|_| Error::Unavailable);
        tx.execute(
            "INSERT INTO replicated_claims(item_id,term,rev,node,acked) VALUES(?1,?2,?3,?4,1)
             ON CONFLICT(item_id) DO UPDATE SET term=?2,rev=?3,node=?4,acked=1",
            params![id, version(next.term)?, version(next.rev)?, next.node],
        )?;
    }
    Ok(true)
}
