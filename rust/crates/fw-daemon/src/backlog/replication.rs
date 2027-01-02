//! Claim transitions under the failover lease (`backlog_main = lease_leader`).
//!
//! In order: refuse a stale leader term, send anything successors have not
//! confirmed, apply what an earlier leader replicated, run the ordinary claim
//! operation, and replicate its result before reporting success. The operation
//! and the mark that it is unconfirmed commit together.
mod rollback;
pub(super) use rollback::reserved_key;
use rollback::revert;

use super::distributed_claims::{self, Caller, Op, Worker};
use super::*;
use crate::failover_leases::backlog_log::{
    ClaimLog, ClaimRecord, Leadership, is_head_sha, is_lease_digest, lease_digest,
};
use crate::workload_balancer::WorkloadBalancer;
use fw_contract::backlog_claims::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::BTreeMap;

type Reply = (u16, Value);

/// Keeps room in the claim log for every live claim to complete.
const MAX_PR_URL_BYTES: usize = 256;
/// Stored size of the receipt sent for an item that was closed outside its claim.
/// With the link and head commit it stays inside the log's settlement reserve.
const MAX_CLOSE_RECEIPT_BYTES: usize = 1024;
/// What is kept of the reference and of the note when that receipt is too long.
const MAX_CLOSE_TEXT_BYTES: usize = 256;
/// Wait for a writer while reading unpublished records.
const PENDING_READ_TIMEOUT_MS: u64 = 1_000;
/// Attempts at a claim while other claims keep ending under it.
const MAX_ENDED_RETRIES: usize = 4;

fn refusal(code: &str) -> Reply {
    (503, json!({"error": {"code": code}}))
}

/// Told about an item around the change to it, inside the write transaction.
pub(super) trait Staging {
    /// The item before the change, to undo it with.
    fn image(&self, tx: &Transaction, id: &str) -> Result<Option<String>>;
    /// `now` is what the transaction's sweep returned before `image`.
    fn stage(&self, tx: &Transaction, id: &str, prior: Option<String>, now: DateTime<Utc>) -> Result<()>;
}

/// Without a lease leader there is nothing to replicate.
impl Staging for () {
    fn image(&self, _: &Transaction, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn stage(&self, _: &Transaction, _: &str, _: Option<String>, _: DateTime<Utc>) -> Result<()> {
        Ok(())
    }
}

/// Stages the changes of the term that admitted the request.
struct Leading<'a> {
    balancer: &'a WorkloadBalancer,
    lead: &'a Leadership,
    node: Option<String>,
    claim: bool,
    refused: Cell<Option<&'static str>>,
    /// A claim ended here that the log still holds, so nothing was changed.
    unretired: Cell<bool>,
}

impl Leading<'_> {
    fn refuse<T>(&self, code: &'static str) -> Result<T> {
        self.refused.set(Some(code));
        Err(Error::Unavailable)
    }
    /// The lease may have moved since admission, for example during a git probe.
    fn still_leads(&self) -> Result<()> {
        if self.balancer.claim_term() != Some(self.lead.term) {
            return self.refuse("lease_fenced");
        }
        Ok(())
    }
    /// Whether the log holds a claim, other than on `id`, that this ledger does not.
    fn holds_ended(&self, tx: &Transaction, id: &str) -> Result<bool> {
        let mut ended = tx.prepare("SELECT 1 FROM backlog_items WHERE id=? AND claim_lease_id IS NULL")?;
        for (other, held) in &self.lead.items {
            if other != id && held.lease_id.is_some() && ended.exists([other])? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Staging for Leading<'_> {
    fn image(&self, tx: &Transaction, id: &str) -> Result<Option<String>> {
        #[cfg(test)]
        seam::reach(seam::At::Mutate);
        self.still_leads()?;
        Ok(tx.query_row(
            "SELECT json_array(q.status,q.claim_owner_host,q.claim_worker_id,q.claim_lease_id,
             q.claim_expires_at,q.claim_pr_url,q.terminal_receipt_json,q.head_sha,q.updated_at,
             r.term,r.rev,r.node,q.file_scope) FROM backlog_items AS q
             LEFT JOIN replicated_claims AS r ON r.item_id=q.id WHERE q.id=?",
            [id],
            |r| r.get(0),
        )
        .optional()?)
    }

    /// Also refuses, and so rolls the change back, if its record would not fit.
    fn stage(&self, tx: &Transaction, id: &str, prior: Option<String>, now: DateTime<Utc>) -> Result<()> {
        self.still_leads()?;
        // A claim can end after `retire`. Publishing a grant beside its held
        // record would let a successor restore both.
        if self.claim && self.holds_ended(tx, id)? {
            self.unretired.set(true);
            return Err(Error::Unavailable);
        }
        let mut next = record(tx, id, now.timestamp_millis())?;
        // The new version commits with the change, so a crash before `flush`
        // cannot leave the change under the version of an earlier one.
        let held: Option<(i64, Option<String>)> = tx
            .query_row("SELECT rev,node FROM replicated_claims WHERE item_id=?", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let (local, kept_node) = held.map_or((0, None), |(rev, node)| (rev.unsigned_abs(), node));
        let kept = self.lead.items.get(id).map_or(0, |r| r.rev).max(local);
        (next.term, next.rev) = (self.lead.term, kept.saturating_add(1));
        let node = if self.claim { self.node.clone() } else { kept_node };
        next.node = node.clone().filter(|_| next.lease_id.is_some());
        if self.lead.items.get(id).is_some_and(|r| r.item != next.item) {
            return self.refuse("leader_ledger_diverged");
        }
        // `flush` publishes exactly this record, so refuse one that peers would not take.
        if !next.valid(self.lead.term) {
            return self.refuse("claim_record_invalid");
        }
        let stored = serde_json::to_string(&next).map_err(|_| Error::Unavailable)?;
        let rev = i64::try_from(next.rev).map_err(|_| Error::Unavailable)?;
        let mut items = self.lead.items.clone();
        items.insert(id.to_owned(), next);
        if !ClaimLog::fits(&items, self.claim) || !self.balancer.claims_publishable(&items, self.claim) {
            return self.refuse("claim_log_full");
        }
        let term = i64::try_from(self.lead.term).map_err(|_| Error::Unavailable)?;
        tx.execute(
            "INSERT INTO replicated_claims(item_id,term,rev,node,acked,prior,unreported,record,staged,adopted_term)
             VALUES(?1,?2,?3,?4,0,?5,?6,?7,
              (SELECT json_array(terminal_receipt_json,status,head_sha) FROM backlog_items WHERE id=?1),?2)
             ON CONFLICT(item_id) DO UPDATE SET term=?2,rev=?3,node=?4,acked=0,prior=?5,
             unreported=?6,record=?7,staged=excluded.staged,adopted_term=?2",
            params![id, term, rev, node, prior, self.claim, stored],
        )?;
        Ok(())
    }
}

pub(super) fn execute(
    balancer: &WorkloadBalancer, op: Op, id: Option<&str>, mut request: Value, caller: Caller,
    clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<Reply> {
    // New items are not replicated, so a successor could not honor claims on them.
    if op == Op::SplitSlice {
        return Ok((409, json!({"error": "unsupported_by_lease_leader"})));
    }
    if op == Op::Complete && request["pr_url"].as_str().is_some_and(|url| url.len() > MAX_PR_URL_BYTES) {
        return Err(Error::Invalid);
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
    let claim = matches!(op, Op::Claim | Op::ClaimNext);
    let mut attempts = 0..MAX_ENDED_RETRIES;
    let (lead, done) = loop {
        if attempts.next().is_none() {
            return Ok(refusal("replication_unconfirmed"));
        }
        // The flush or an earlier attempt may have changed records, so read them again.
        let Some(lead) = balancer.leadership().filter(|next| next.term == lead.term) else {
            return Ok(refusal("lease_fenced"));
        };
        if !with(&shared, |tx| adopt(tx, &lead, clock))? {
            return Ok(refusal("leader_ledger_diverged"));
        }
        if !retire(balancer, &shared, &lead, clock)? {
            return Ok(refusal("replication_unconfirmed"));
        }
        let Some(lead) = balancer.leadership().filter(|next| next.term == lead.term) else {
            return Ok(refusal("lease_fenced"));
        };
        let node = match caller {
            Caller::Local => Some(lead.node_id.clone()),
            Caller::Peer { host, .. } => lead.peers.get(host).cloned(),
        };
        // A later leader could not tell an outsider apart from any other computer.
        if claim && node.is_none() {
            return Ok((409, json!({"error": "claimant_outside_group"})));
        }
        if let Some(node) = node.as_deref().filter(|_| claim)
            && let Some(mut reply) = with_deposits(&shared, |tx, deposits| {
                retried(tx, (op, id, &request), &caller, node, clock, deposits)
            })?
        {
            reply.1["leader_epoch"] = json!(lead.term);
            return Ok(reply);
        }
        #[cfg(test)]
        seam::reach(seam::At::Retired);
        let log = Leading {
            balancer, lead: &lead, node, claim, refused: Cell::new(None), unretired: Cell::new(false),
        };
        let done = distributed_claims::execute_staged(&*shared, op, id, request.clone(), caller, clock, &log);
        if log.unretired.get() {
            continue;
        }
        if let Some(code) = log.refused.get() {
            return Ok(refusal(code));
        }
        break (lead, done);
    };
    let (status, mut body) = done?;
    if status != 200 {
        return Ok((status, body));
    }
    #[cfg(test)]
    seam::reach(seam::At::Publish);
    if !flush(balancer, &shared, &lead, clock)? {
        return Ok(refusal("replication_unconfirmed"));
    }
    if claim {
        let item = body["item"]["id"].as_str().ok_or(Error::Unavailable)?;
        with(&shared, |tx| reported(tx, item))?;
    }
    body["leader_epoch"] = json!(lead.term);
    Ok((status, body))
}

fn with<T>(shared: &Mutex<Ledger>, action: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
    shared.lock().map_err(|_| Error::Unavailable)?.write(action)
}

fn with_deposits<T>(
    shared: &Mutex<Ledger>,
    action: impl FnOnce(&Transaction, &mut Vec<distributed_claims::PheromoneDeposit>) -> Result<T>,
) -> Result<T> {
    let mut deposits = Vec::new();
    let out = with(shared, |tx| action(tx, &mut deposits))?;
    distributed_claims::flush_deposits(deposits);
    Ok(out)
}

fn reported(tx: &Transaction, id: &str) -> Result<()> {
    tx.execute("UPDATE replicated_claims SET unreported=0 WHERE item_id=?", [id])?;
    Ok(())
}

/// A claimant that was told `replication_unconfirmed` and asks again gets the
/// claim made for it, instead of waiting for that claim to expire.
fn retried(
    tx: &Transaction, (op, id, request): (Op, Option<&str>, &Value), caller: &Caller, node: &str,
    clock: &dyn Fn() -> DateTime<Utc>,
    deposits: &mut Vec<distributed_claims::PheromoneDeposit>,
) -> Result<Option<Reply>> {
    fn body<T: serde::de::DeserializeOwned>(request: &Value) -> Result<T> {
        serde_json::from_value(request.clone()).map_err(|_| Error::Invalid)
    }
    let (worker, repo, slice) = match op {
        Op::Claim => {
            let r: ClaimBacklogRequest = body(request)?;
            (Worker::new(caller, r.host_id, r.worker_id, r.lease_ttl_s, &())?, None, None)
        }
        Op::ClaimNext => {
            let r: ClaimNextBacklogRequest = body(request)?;
            let repo = r.project_id.as_deref().map(normalize_repo).transpose()?;
            (Worker::new(caller, r.host_id, r.worker_id, r.lease_ttl_s, &())?, repo, r.slice_id)
        }
        _ => return Ok(None),
    };
    let now = distributed_claims::sweep(tx, clock(), deposits)?;
    let found = tx
        .prepare(
            "SELECT q.id,q.repo FROM replicated_claims AS r JOIN backlog_items AS q ON q.id=r.item_id
             WHERE r.unreported=1 AND r.acked=1 AND q.claim_owner_host=?1 AND q.claim_worker_id=?2
             AND (?3 IS NULL OR q.id=?3) AND (?4 IS NULL OR q.repo=?4) AND (?5 IS NULL OR q.slice_id=?5)
             AND r.node=?6 AND q.claim_expires_at>?7
             ORDER BY q.seq",
        )?
        .query_map(params![worker.host, worker.id, id, repo, slice, node, now.timestamp_millis()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let visible = |repo: &String| match caller {
        Caller::Local => true,
        Caller::Peer { repos, .. } => repos.contains(repo),
    };
    let Some((item, _)) = found.into_iter().find(|(_, repo)| visible(repo)) else {
        return Ok(None);
    };
    reported(tx, &item)?;
    distributed_claims::granted(tx, &item, caller).map(Some)
}

pub(super) fn digest(repo: &str, title: &str) -> String {
    let digest = Sha256::new().chain_update(repo).chain_update([0]).chain_update(title).finalize();
    hex::encode(&digest[..8])
}

/// What an item ID means: the digest of its repository and title at creation.
/// A proposal has no claim identity until reviewed, even if a peer has matching work.
/// Retitling keeps it. A row from before the column gets it on first use.
fn identity(tx: &Transaction, id: &str) -> Result<Option<String>> {
    let found: Option<(Option<String>, String, String)> = tx
        .query_row("SELECT identity_hash,repo,title FROM backlog_items WHERE id=? AND status!='proposed'", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((stored, repo, title)) = found else { return Ok(None) };
    if stored.is_some() {
        return Ok(stored);
    }
    let fresh = digest(&repo, &title);
    tx.execute(
        "UPDATE backlog_items SET identity_hash=?2 WHERE id=?1 AND terminal_receipt_json IS NULL",
        params![id, fresh],
    )?;
    Ok(Some(fresh))
}

fn record(tx: &Transaction, id: &str, now: i64) -> Result<ClaimRecord> {
    let item = identity(tx, id)?.ok_or(Error::Missing)?;
    Ok(tx.query_row(
        "SELECT status,claim_worker_id,claim_lease_id,claim_expires_at,claim_pr_url,
         terminal_receipt_json,claim_fence_epoch,head_sha,file_scope FROM backlog_items WHERE id=?",
        [id],
        |r| {
            let receipt: Option<String> = r.get(5)?;
            let head: Option<String> = r.get(7)?;
            let lease = r.get::<_, Option<String>>(2)?.map(|lease| {
                if is_lease_digest(&lease) { lease } else { lease_digest(&lease) }
            });
            let scope: Option<String> = r.get(8)?;
            Ok(ClaimRecord {
                item,
                status: r.get(0)?,
                worker: r.get(1)?,
                // Only a held claim restricts who else may work on these paths.
                scope: scope.filter(|_| lease.is_some()).and_then(|json| serde_json::from_str(&json).ok()),
                lease_id: lease,
                ttl_ms: r.get::<_, Option<i64>>(3)?.map(|end| time_left(end, now)),
                pr_url: r.get(4)?,
                head_sha: head.filter(|sha| receipt.is_some() && is_head_sha(sha)),
                receipt,
                fence: r.get(6)?,
                ..ClaimRecord::default()
            })
        },
    )?)
}

fn time_left(end: i64, now: i64) -> i64 {
    end.saturating_sub(now).clamp(0, MAX_LEASE_TTL_S * 1000)
}

/// The record for an item that is closed here while the log still holds its claim.
/// The full receipt stays in this ledger. A long one is shortened for the others.
fn closed(mut next: ClaimRecord) -> Result<ClaimRecord> {
    let escaped = |c: char| c.is_control() || matches!(c, '"' | '\\');
    let brief = |text: &str| {
        let mut kept = String::new();
        for c in text.chars().map(|c| if escaped(c) { ' ' } else { c }) {
            if kept.len() + c.len_utf8() > MAX_CLOSE_TEXT_BYTES {
                break;
            }
            kept.push(c);
        }
        let kept = kept.trim();
        if kept.is_empty() { "shortened".to_owned() } else { kept.to_owned() }
    };
    (next.node, next.worker, next.lease_id, next.ttl_ms) = (None, None, None, None);
    next.scope = None;
    next.pr_url = next
        .pr_url
        .filter(|url| !url.is_empty() && url.len() <= MAX_PR_URL_BYTES && !url.contains(escaped));
    let text = next.receipt.take().ok_or(Error::Unavailable)?;
    let stored = serde_json::to_vec(&text).map_err(|_| Error::Unavailable)?.len();
    next.receipt = Some(if stored <= MAX_CLOSE_RECEIPT_BYTES {
        text
    } else {
        let mut receipt: TerminalReceipt = serde_json::from_str(&text).map_err(|_| Error::Unavailable)?;
        receipt.reference = brief(&receipt.reference);
        receipt.note = brief(&receipt.note);
        serde_json::to_string(&receipt).map_err(|_| Error::Unavailable)?
    });
    Ok(next)
}

/// Publishes the end of each claim that the log still holds but this ledger no
/// longer does (expired or closed), so it stops taking room. A closed item is
/// published as closed: as `todo`, a later leader could grant it again. The item
/// and its claim token stay in the log. Call it after `adopt`.
fn retire(
    balancer: &WorkloadBalancer, shared: &Mutex<Ledger>, lead: &Leadership,
    clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<bool> {
    let ended = with_deposits(shared, |tx, deposits| {
        let now = distributed_claims::sweep(tx, clock(), deposits)?.timestamp_millis();
        let mut ended = BTreeMap::new();
        for (id, held) in lead.items.iter().filter(|(_, r)| r.lease_id.is_some()) {
            let found = tx
                .query_row(
                    "SELECT claim_fence_epoch,terminal_receipt_json IS NOT NULL FROM backlog_items
                     WHERE id=? AND claim_lease_id IS NULL",
                    [id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
                )
                .optional()?;
            let Some((fence, terminal)) = found else { continue };
            let mut next = if terminal { closed(record(tx, id, now)?)? } else { held.clone() };
            // The log retains the last issued claim token. An expiry advances
            // the local ledger once without issuing that epoch to a worker.
            // The next grant advances the ledger again and publishes its token.
            let expired = !terminal
                && distributed_claims::last_lease_event(tx, id)?.as_deref() == Some("lease_expired");
            let issued = if expired { fence.saturating_sub(1) } else { fence };
            (next.term, next.rev) = (lead.term, held.rev.saturating_add(1));
            next.fence = held.fence.max(issued);
            (next.node, next.worker, next.lease_id, next.ttl_ms) = (None, None, None, None);
            next.scope = None;
            if next.status == "in_progress" {
                next.status = "todo".into();
            }
            ended.insert(id.clone(), next);
        }
        Ok(ended)
    })?;
    if ended.is_empty() {
        return Ok(true);
    }
    let versions: Vec<_> = ended.iter().map(|(id, r)| (id.clone(), r.term, r.rev)).collect();
    if balancer.publish_claims(ended).is_err() {
        return Ok(false);
    }
    with(shared, |tx| {
        for (id, term, rev) in &versions {
            let version = |n: u64| i64::try_from(n).map_err(|_| Error::Unavailable);
            tx.execute(
                "UPDATE replicated_claims SET term=?2,rev=?3,node=NULL WHERE item_id=?1",
                params![id, version(*term)?, version(*rev)?],
            )?;
        }
        Ok(true)
    })
}

/// Replicates unconfirmed transitions of this term, and undoes those of earlier
/// terms. `false` if successors did not all store them.
fn flush(
    balancer: &WorkloadBalancer, shared: &Mutex<Ledger>, lead: &Leadership,
    clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<bool> {
    let records = with(shared, |tx| {
        // A returning leader's local deadlines may be obsolete. Reap only
        // after adoption has restored the current term's remaining lease time.
        let swept = distributed_claims::clock_tick(tx, clock())?;
        let now = swept.timestamp_millis();
        let pending = tx
            .prepare("SELECT item_id,term,rev,record FROM replicated_claims WHERE acked=0")?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<String>>(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut records = BTreeMap::new();
        for (id, term, rev, stored) in pending {
            let version = (term.unsigned_abs(), rev.unsigned_abs());
            // Another term began first. Keep the change only if the group has it.
            if version.0 != lead.term {
                if lead.items.get(&id).is_some_and(|r| r.version() == version) {
                    tx.execute("UPDATE replicated_claims SET acked=1 WHERE item_id=?", [&id])?;
                } else {
                    revert(tx, &id, &swept.to_rfc3339())?;
                }
                continue;
            }
            // Without the staged record there is nothing safe to send.
            let Some(mut next) = stored.and_then(|json| serde_json::from_str::<ClaimRecord>(&json).ok()) else {
                revert(tx, &id, &swept.to_rfc3339())?;
                continue;
            };
            let kept = lead.items.get(&id).map_or(0, |r| r.rev);
            // A retry carries a new time left, so it needs a version of its own.
            let rev = rev.unsigned_abs().max(kept) + 1;
            tx.execute(
                "UPDATE replicated_claims SET rev=? WHERE item_id=?",
                params![i64::try_from(rev).map_err(|_| Error::Unavailable)?, id],
            )?;
            (next.term, next.rev) = (lead.term, rev);
            if next.lease_id.is_some() {
                // A claim that has since ended here has no time left. `retire` then clears it.
                let (lease, end): (Option<String>, Option<i64>) = tx.query_row(
                    "SELECT claim_lease_id,claim_expires_at FROM backlog_items WHERE id=?",
                    [&id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                let same = lease.is_some_and(|l| {
                    next.lease_id.as_deref() == Some(&if is_lease_digest(&l) { l } else { lease_digest(&l) })
                });
                next.ttl_ms = Some(end.filter(|_| same).map_or(0, |end| time_left(end, now)));
            }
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
            tx.execute("UPDATE replicated_claims SET acked=1,prior=NULL WHERE item_id=?", [id])?;
        }
        Ok(true)
    })
}

/// Applies records newer than what this ledger holds, and once per term restarts
/// the time of each held claim. `false`, changing nothing from the log, if an ID
/// names a different item here or none at all.
fn adopt(tx: &Transaction, lead: &Leadership, clock: &dyn Fn() -> DateTime<Utc>) -> Result<bool> {
    let now = distributed_claims::clock_tick(tx, clock())?;
    let mut newer = Vec::new();
    let mut retaken = Vec::new();
    for (id, next) in &lead.items {
        if identity(tx, id)?.as_deref() != Some(next.item.as_str()) {
            eprintln!("fw-daemon: backlog item {id} differs from the lease leader's log");
            return Ok(false);
        }
        let terminal: bool = tx.query_row(
            "SELECT terminal_receipt_json IS NOT NULL FROM backlog_items WHERE id=?", [id], |r| r.get(0))?;
        let applied = tx
            .query_row("SELECT term,rev,adopted_term FROM replicated_claims WHERE item_id=?", [id], |r| {
                let version = (r.get::<_, i64>(0)?.unsigned_abs(), r.get::<_, i64>(1)?.unsigned_abs());
                Ok((version, r.get::<_, Option<i64>>(2)?.map(i64::unsigned_abs)))
            })
            .optional()?;
        if applied.is_none_or(|(version, _)| version < next.version()) {
            newer.push((id, next, terminal));
        } else if !terminal
            && next.lease_id.is_some()
            && applied.is_some_and(|(version, term)| version == next.version() && term != Some(lead.term))
        {
            retaken.push((id, next));
        }
    }
    // `absorb` can raise a token without a new version, so take every token. The
    // next claim made here then never repeats one that was given out elsewhere. A
    // closed item is never claimed again, and its row can no longer change.
    for (id, next) in &lead.items {
        tx.execute(
            "UPDATE backlog_items SET claim_fence_epoch=?2 WHERE id=?1 AND claim_fence_epoch<?2
             AND terminal_receipt_json IS NULL",
            params![id, next.fence],
        )?;
    }
    let stamp = now.to_rfc3339();
    let adopted = i64::try_from(lead.term).map_err(|_| Error::Unavailable)?;
    // Another computer led since, and gave these claims their full time again.
    for (id, next) in retaken {
        let lease: Option<String> = tx.query_row(
            "SELECT claim_lease_id FROM backlog_items WHERE id=?", [id], |r| r.get(0))?;
        let held = lease.is_some_and(|l| {
            next.lease_id.as_deref() == Some(&if is_lease_digest(&l) { l } else { lease_digest(&l) })
        });
        // It ran out here in the meantime, so restore all of it.
        if !held {
            newer.push((id, next, false));
            continue;
        }
        tx.execute(
            "UPDATE backlog_items SET claim_expires_at=?2,updated_at=?3 WHERE id=?1",
            params![id, next.ttl_ms.map(|ttl| now.timestamp_millis().saturating_add(ttl)), stamp],
        )?;
        tx.execute("UPDATE replicated_claims SET adopted_term=?2 WHERE item_id=?1", params![id, adopted])?;
        event(tx, id, &stamp, "lease_adopted")?;
    }
    for (id, next, terminal) in newer {
        // A closed item never reopens. `retire` tells the group that it is closed.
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
            // A claimant outside the group has no node ID. Its claim still holds.
            let host = host.or_else(|| Some("unlisted computer".into()));
            let expires = next.ttl_ms.map(|ttl| now.timestamp_millis().saturating_add(ttl));
            // The holder's scope decides what else may be granted while it holds.
            let scope = file_scope::store(next.scope.as_deref().unwrap_or_default())?;
            tx.execute(
                "UPDATE backlog_items SET status=CASE WHEN ?1 OR status='in_progress' THEN ?2 ELSE status END,
                 claim_owner_host=?3,claim_worker_id=?4,claim_lease_id=?5,claim_expires_at=?6,claim_pr_url=?7,
                 terminal_receipt_json=?8,updated_at=?9,
                 head_sha=coalesce(?11,head_sha),file_scope=CASE WHEN ?12 THEN ?13 ELSE file_scope END
                 WHERE id=?10",
                params![
                    held || next.receipt.is_some(), next.status, host.filter(|_| held), next.worker,
                    next.lease_id, expires, next.pr_url, next.receipt, stamp, id, next.head_sha,
                    held, scope
                ],
            )?;
            event(tx, id, &stamp, "lease_adopted")?;
        }
        let version = |n: u64| i64::try_from(n).map_err(|_| Error::Unavailable);
        tx.execute(
            "INSERT INTO replicated_claims(item_id,term,rev,node,acked,adopted_term) VALUES(?1,?2,?3,?4,1,?5)
             ON CONFLICT(item_id) DO UPDATE SET term=?2,rev=?3,node=?4,acked=1,prior=NULL,unreported=0,
             adopted_term=?5",
            params![id, version(next.term)?, version(next.rev)?, next.node, adopted],
        )?;
    }
    Ok(true)
}

/// Records of `term` that are committed here but not yet on every successor. A
/// separate reader, so no caller has to hold the ledger while asking.
pub(crate) fn pending_records(dir: &Path, term: u64) -> Result<Vec<(String, ClaimRecord)>> {
    if !dir.join("backlog.sqlite3").exists() {
        return Ok(Vec::new());
    }
    let db = Ledger::open_readonly(dir, PENDING_READ_TIMEOUT_MS)?;
    let term = i64::try_from(term).map_err(|_| Error::Unavailable)?;
    let rows = db
        .prepare("SELECT item_id,record FROM replicated_claims WHERE acked=0 AND term=? AND record IS NOT NULL")?
        .query_map([term], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(id, json)| Ok((id, serde_json::from_str(&json).map_err(|_| Error::Unavailable)?)))
        .collect()
}

/// A test acts here as a concurrent takeover would.
#[cfg(test)]
mod intake_tests;

#[cfg(test)]
pub(crate) mod seam {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum At {
        /// After ended claims were published, before the change.
        Retired,
        /// After any git probe, before the change.
        Mutate,
        /// After the change committed, before it is replicated.
        Publish,
    }
    type Action = Box<dyn FnOnce()>;
    thread_local!(static NEXT: std::cell::RefCell<Option<(At, Action)>> = Default::default());
    pub(crate) fn once(at: At, action: impl FnOnce() + 'static) {
        NEXT.set(Some((at, Box::new(action))));
    }
    pub(super) fn reach(at: At) {
        let due = NEXT.with_borrow_mut(|next| next.take_if(|(due, _)| *due == at));
        if let Some((_, action)) = due {
            action();
        }
    }
}
