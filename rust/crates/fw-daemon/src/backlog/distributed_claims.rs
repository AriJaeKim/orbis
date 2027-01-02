//! Task leases for several computers. Runs only on Main.
//!
//! A lease ID proves ownership, so only the claim response carries it. Lists,
//! events and conflict replies name the holder without it.
//!
//! Pre-dispatch `git merge-tree` probes execute outside SQLite write transactions
//! and outside `Mutex<Ledger>` (via `execute_with_access`), then re-verify active
//! holders inside a short `BEGIN IMMEDIATE` grant transaction.
use super::replication::Staging;
use super::*;
use crate::failover_leases::backlog_log::{is_lease_digest, lease_digest};
use fw_contract::backlog_claims::*;
use fw_core::boot_clock::{BootClock, ClockReading};
use serde_json::{Value, json};
use std::time::Instant;

mod conflicts;
mod pheromones;
mod transitions;
use conflicts::*;
pub(super) use pheromones::{PheromoneDeposit, flush_deposits};
use pheromones::{
    effective_item_score, ledger_scope, priority_rank, worker_penalties_with_pending,
};
pub(super) use transitions::last_lease_event;
use transitions::{complete, heartbeat, release, split};

const MAX_WORKER_BYTES: usize = 128;
const MAX_HOST_BYTES: usize = 253;
const MAX_PR_URL_BYTES: usize = 1024;
/// Limit for one request, and for all children that one parent ever gets.
const MAX_CHILDREN: usize = 50;
/// Maximum snapshot-probe-commit retries when active holders change during a git probe.
const MAX_CLAIM_PROBE_RETRIES: usize = 4;

/// An item that nobody works on. Leases, refill runs and unfinished children exclude it.
/// Only a sweep can release an expired lease. Refill must never bypass one.
const OPEN: &str = "status='todo' AND terminal_receipt_json IS NULL
 AND claim_lease_id IS NULL
 AND NOT EXISTS (SELECT 1 FROM refill_claims WHERE item_id=q.id)
 AND NOT EXISTS (SELECT 1 FROM backlog_items AS child
   WHERE child.parent_id=q.id AND child.terminal_receipt_json IS NULL)";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Op {
    SplitSlice,
    ClaimNext,
    Claim,
    Heartbeat,
    Release,
    Complete,
}

pub(super) fn parse_path(path: &str) -> Option<(Op, Option<&str>)> {
    Some(match path.strip_prefix("/v1/backlog/")? {
        "split-slice" => (Op::SplitSlice, None),
        "claim-next" => (Op::ClaimNext, None),
        rest => {
            let (id, op) = rest.split_once('/')?;
            let op = match op {
                "claim" => Op::Claim,
                "heartbeat" => Op::Heartbeat,
                "release" => Op::Release,
                "complete" => Op::Complete,
                _ => return None,
            };
            (op, Some(id).filter(|id| !id.is_empty())?.into())
        }
    })
}
pub(crate) fn is_lease_path(path: &str) -> bool {
    parse_path(path).is_some()
}

#[derive(Clone, Copy)]
pub(super) enum Caller<'a> {
    Local,
    /// `host` is the authenticated link name. `repos` are the only visible repositories.
    Peer { host: &'a str, repos: &'a [String] },
}
impl Caller<'_> {
    fn sees(&self, repo: &str) -> bool {
        match self {
            Self::Local => true,
            Self::Peer { repos, .. } => repos.iter().any(|r| r == repo),
        }
    }
    fn holds(&self, host: Option<&str>) -> bool {
        match self {
            Self::Local => true,
            Self::Peer { host: name, .. } => host == Some(name),
        }
    }
    /// Local checkout paths are not useful to, or meant for, another computer.
    fn view(&self, tx: &Transaction, id: &str) -> Result<Value> {
        let mut item = serde_json::to_value(snapshot::item(tx, id)?).map_err(|_| Error::Unavailable)?;
        if matches!(self, Self::Peer { .. }) {
            item["worktree"] = Value::Null;
        }
        Ok(item)
    }
}

/// Abstracts ledger access so callers holding a `Mutex<Ledger>` drop the mutex guard
/// while external git probes execute, then re-acquire only for short DB reads/writes.
pub(super) trait LedgerAccess {
    fn with_ledger<T>(&mut self, action: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T>;
}
#[cfg(test)]
impl LedgerAccess for &mut Ledger {
    fn with_ledger<T>(&mut self, action: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
        action(self)
    }
}
impl LedgerAccess for &Mutex<Ledger> {
    fn with_ledger<T>(&mut self, action: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
        let mut guard = self.lock().map_err(|_| Error::Unavailable)?;
        action(&mut guard)
    }
}

pub(super) struct Worker<'a> {
    pub(super) host: String,
    pub(super) id: String,
    ttl: i64,
    log: &'a dyn Staging,
}
impl<'a> Worker<'a> {
    pub(super) fn new(caller: &Caller, host: Option<String>, id: String, ttl: Option<i64>, log: &'a dyn Staging) -> Result<Self> {
        let host = match caller {
            Caller::Local => host.or_else(sysinfo::System::host_name).ok_or(Error::Invalid)?,
            Caller::Peer { host, .. } => (*host).to_owned(),
        };
        Ok(Self { host: label(host, MAX_HOST_BYTES)?, id: label(id, MAX_WORKER_BYTES)?, ttl: ttl_ms(ttl)?, log })
    }
}
fn label(text: String, max: usize) -> Result<String> {
    let text = text.trim();
    if text.is_empty() || text.len() > max || text.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(text.to_owned())
}
fn ttl_ms(ttl: Option<i64>) -> Result<i64> {
    let ttl = ttl.unwrap_or(DEFAULT_LEASE_TTL_S);
    (MIN_LEASE_TTL_S..=MAX_LEASE_TTL_S).contains(&ttl).then(|| ttl * 1000).ok_or(Error::Invalid)
}
pub(super) fn timestamp(ms: i64) -> Result<String> {
    Ok(DateTime::from_timestamp_millis(ms).ok_or(Error::Unavailable)?.to_rfc3339())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GitLoc {
    worktree: Option<String>,
    head_sha: Option<String>,
    branch: Option<String>,
}
impl GitLoc {
    fn git_ref(&self) -> Option<&str> {
        self.head_sha.as_deref().map(str::trim).filter(|s| !s.is_empty())
            .or_else(|| self.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    }
}

struct Row {
    repo: String, status: String, priority: String, child: bool, terminal: bool,
    slice: Option<String>, scope: Vec<String>, git: GitLoc,
    lease: Option<String>, host: Option<String>, worker: Option<String>, expires: Option<i64>,
}
fn load(conn: &Connection, id: &str, caller: &Caller) -> Result<Row> {
    let (row, scope) = conn
        .query_row(
            "SELECT repo,status,priority,terminal_receipt_json IS NOT NULL,slice_id,claim_lease_id,
             claim_owner_host,claim_worker_id,claim_expires_at,file_scope,parent_id IS NOT NULL,
             worktree,head_sha,branch FROM backlog_items WHERE id=?",
            [id],
            |r| Ok((
                Row {
                    repo: r.get(0)?, status: r.get(1)?, priority: r.get(2)?,
                    child: r.get(10)?, terminal: r.get(3)?, slice: r.get(4)?,
                    scope: Vec::new(),
                    git: GitLoc { worktree: r.get(11)?, head_sha: r.get(12)?, branch: r.get(13)? },
                    lease: r.get(5)?, host: r.get(6)?, worker: r.get(7)?, expires: r.get(8)?,
                },
                r.get(9)?,
            )),
        )
        .optional()?
        .filter(|(row, _): &(Row, _)| caller.sees(&row.repo))
        .ok_or(Error::Missing)?;
    Ok(Row { scope: file_scope::parse(scope)?, ..row })
}

type Reply = (u16, Value);

fn held_by(
    code: &str, id: &str, host: &Option<String>, worker: &Option<String>, expires: Option<i64>,
) -> Result<Reply> {
    Ok((409, json!({
        "error": code, "id": id, "claimed_by_host": host, "worker_id": worker,
        "expires_at": expires.map(timestamp).transpose()?,
    })))
}
fn refused(code: &str, id: &str, row: &Row) -> Result<Reply> {
    Ok((409, json!({"error": code, "id": id, "status": row.status})))
}

/// Whether automatic refill must leave `id` alone.
/// Runs inside SQLite `BEGIN IMMEDIATE`, so it checks static policy scopes only (never spawns git).
pub(super) fn refill_conflict(tx: &Transaction, id: &str, now: DateTime<Utc>) -> Result<bool> {
    let sql = format!("SELECT 1 FROM backlog_items AS q WHERE {OPEN} AND id=?1");
    if !tx.prepare(&sql)?.exists([id])? { return Ok(true); }
    let row = load(tx, id, &Caller::Local)?;
    let active = holders_conn(tx, &row.repo, now)?;
    Ok(find_static_conflict(&active, id, &row.scope).is_some())
}

/// The shared anchor and expiries use the same scale, even if the caller
/// sampled UTC before a correction. A failed boot tick returns Unavailable.
fn lease_now(db: &Connection, _label: DateTime<Utc>) -> Result<DateTime<Utc>> {
    #[cfg(test)]
    let Some(clock) = schema::TEST_CLOCK.with_borrow(Clone::clone) else { return Ok(_label) };
    #[cfg(not(test))]
    let clock = fw_core::boot_clock::SystemBootClock;
    let (boot, wall_ms): (i64, i64) = db.query_row(
        "SELECT boot_ms,wall_ms FROM backlog_lease_clock", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let anchor = ClockReading { boot_ms: boot.try_into().map_err(|_| Error::Unavailable)?, wall_ms };
    anchor.projected_wall_ms(clock.boot_ms()).and_then(DateTime::from_timestamp_millis).ok_or(Error::Unavailable)
}

/// Keep the same anchor while leases are live unless the schema moves all
/// deadlines together. The transaction uses one tick for sweep and mutation.
pub(super) fn clock_tick(tx: &Transaction, label: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let has_active = tx.prepare("SELECT 1 FROM backlog_items WHERE claim_lease_id IS NOT NULL")?.exists([])?
        || tx.prepare("SELECT 1 FROM refill_claims")?.exists([])?;
    if !has_active || schema::clock_due(tx)? {
        schema::follow_clock(tx)?;
    }
    lease_now(tx, label)
}

pub(super) fn sweep(
    tx: &Transaction,
    label: DateTime<Utc>,
    deposits: &mut Vec<PheromoneDeposit>,
) -> Result<DateTime<Utc>> {
    let now = clock_tick(tx, label)?;
    reap_expired_staged(tx, now, REAP_BATCH, deposits)?;
    Ok(now)
}

// Refill and maintenance have no leader term. Only the replicated claim
// path may reap in lease_leader mode, after adopting the current deadlines.
fn can_reap_locally(db: &Connection) -> bool {
    db.path().and_then(|p| Path::new(p).parent()).is_some_and(|dir| !authority::refill_held(dir))
}

pub(super) fn local_tick(
    tx: &Transaction,
    label: DateTime<Utc>,
    deposits: &mut Vec<PheromoneDeposit>,
) -> Result<DateTime<Utc>> {
    if can_reap_locally(tx) { sweep(tx, label, deposits) } else { clock_tick(tx, label) }
}

fn sweep_target(
    tx: &Transaction,
    label: DateTime<Utc>,
    id: Option<&str>,
    deposits: &mut Vec<PheromoneDeposit>,
) -> Result<DateTime<Utc>> {
    let now = sweep(tx, label, deposits)?;
    // The requested item can fall outside the bounded batch.
    if let Some(id) = id && tx.prepare(
        "SELECT 1 FROM backlog_items WHERE id=? AND claim_expires_at<=?"
    )?.exists(params![id, now.timestamp_millis()])?
        && let Some(deposit) = reopen(tx, id, now, "lease_expired")?
    {
        deposits.push(deposit);
    }
    Ok(now)
}

const REAP_BATCH: usize = 64;

impl Ledger {
    /// Reclaim at most 64 expired leases in expiry and insertion order.
    /// Call again after a full batch. The shared boot clock accounts for wall-clock steps.
    pub fn reap_orphans(&mut self, limit: usize) -> Result<usize> {
        let mut deposits = Vec::new();
        let count = self.write(|tx| {
            if !can_reap_locally(tx) { return Ok(0); }
            reap_expired_staged(tx, clock_tick(tx, Utc::now())?, limit.min(REAP_BATCH), &mut deposits)
        })?;
        flush_deposits(deposits);
        Ok(count)
    }
}

fn reap_expired_staged(
    tx: &Transaction,
    now: DateTime<Utc>,
    limit: usize,
    deposits: &mut Vec<PheromoneDeposit>,
) -> Result<usize> {
    let expired = tx
        .prepare("SELECT id FROM backlog_items
                  WHERE claim_lease_id IS NOT NULL AND claim_expires_at<=?
                  ORDER BY claim_expires_at,seq LIMIT ?")?
        .query_map(params![now.timestamp_millis(), limit as i64], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in &expired {
        if let Some(deposit) = reopen(tx, id, now, "lease_expired")? {
            deposits.push(deposit);
        }
    }
    Ok(expired.len())
}
/// Skip the write lock unless a deadline or the shared clock needs attention.
pub(super) fn sweep_expired(db: &mut Ledger, now: DateTime<Utc>) -> Result<()> {
    // A concurrent clock correction must not separate the expiry from its anchor.
    let tx = db.0.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let first: Option<i64> = tx.query_row(
        "SELECT min(claim_expires_at) FROM backlog_items WHERE claim_lease_id IS NOT NULL", [], |r| r.get(0))?;
    let Some(end) = first else { return Ok(()) };
    let due = schema::clock_due(&tx)? || end <= lease_now(&tx, now)?.timestamp_millis();
    tx.commit()?;
    if due {
        let mut deposits = Vec::new();
        db.write(|tx| sweep(tx, now, &mut deposits))?;
        flush_deposits(deposits);
    }
    Ok(())
}
fn reopen(tx: &Transaction, id: &str, now: DateTime<Utc>, kind: &str) -> Result<Option<PheromoneDeposit>> {
    let expired_holder = if kind == "lease_expired" {
        tx.query_row(
            "SELECT claim_owner_host,claim_worker_id FROM backlog_items WHERE id=? AND claim_lease_id IS NOT NULL",
            [id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
    } else {
        None
    };
    let stamp = now.to_rfc3339();
    // A collector may have moved the task on, for example to in_review. Keep that.
    let changed = tx.execute(
        "UPDATE backlog_items SET status=CASE status WHEN 'in_progress' THEN 'todo' ELSE status END,
         claim_owner_host=NULL,claim_worker_id=NULL,claim_lease_id=NULL,claim_expires_at=NULL,updated_at=?,
         claim_fence_epoch=claim_fence_epoch+?
         WHERE id=? AND claim_lease_id IS NOT NULL",
        params![stamp, kind == "lease_expired", id],
    )?;
    if changed != 1 { return Err(Error::Conflict); }
    event(tx, id, &stamp, kind)?;
    Ok(expired_holder.map(|(host, worker)| {
        PheromoneDeposit::lease_expired(ledger_scope(tx), host, worker, id.to_owned(), now.timestamp_millis())
    }))
}

/// The conditional update is the claim. One writer sees it change a row.
fn grant(tx: &Transaction, id: &str, by: &Worker, now: DateTime<Utc>, caller: &Caller) -> Result<Option<Reply>> {
    let lease = crate::storage::nonce().map_err(|_| Error::Unavailable)?;
    let expires = now.timestamp_millis() + by.ttl;
    let stamp = now.to_rfc3339();
    let prior = by.log.image(tx, id)?;
    let changed = tx.execute(
        &format!(
            "UPDATE backlog_items AS q SET status='in_progress',claim_lease_id=?2,claim_owner_host=?3,
             claim_worker_id=?4,claim_expires_at=?5,claim_pr_url=NULL,updated_at=?6,
             claim_fence_epoch=claim_fence_epoch+1 WHERE id=?1 AND {OPEN}"
        ),
        params![id, lease, by.host, by.id, expires, stamp],
    )?;
    if changed == 0 { return Ok(None); }
    event(tx, id, &stamp, "lease_claimed")?;
    by.log.stage(tx, id, prior, now)?;
    granted(tx, id, caller).map(Some)
}

/// The reply that hands a claimant its lease.
pub(super) fn granted(tx: &Transaction, id: &str, caller: &Caller) -> Result<Reply> {
    let row = load(tx, id, caller)?;
    Ok((200, json!({
        "ok": true, "item": caller.view(tx, id)?, "lease_id": row.lease,
        "claimed_by_host": row.host, "worker_id": row.worker,
        "expires_at": row.expires.map(timestamp).transpose()?,
        "claim_fence_epoch": fencing::fence_epoch(tx, id)?,
    })))
}

enum ClaimSnapshot {
    Immediate(Reply),
    Probe { repo: String, git: GitLoc, active: Vec<Holder>, sig: HolderSig },
}

fn claim_precheck(id: &str, row: &Row, active: &[Holder]) -> Result<Option<Reply>> {
    if row.lease.is_some() {
        return held_by("already_claimed", id, &row.host, &row.worker, row.expires).map(Some);
    }
    if row.terminal { return refused("already_terminal", id, row).map(Some); }
    find_static_conflict(active, id, &row.scope)
        .map(|(holder, conflicts)| file_scope_conflict_reply(holder, &conflicts, "file_scope")).transpose()
}

fn claim_with_probe_access<A: LedgerAccess>(
    access: &mut A, id: &str, by: &Worker, caller: &Caller,
    clock: &dyn Fn() -> DateTime<Utc>, explicit_probe: Option<&GitProbeContext<'_>>,
) -> Result<Reply> {
    let deadline = Instant::now() + Duration::from_secs(file_scope::TOTAL_PROBE_BUDGET_SECS);
    for _ in 0..MAX_CLAIM_PROBE_RETRIES {
        let mut deposits = Vec::new();
        let snapshot = access.with_ledger(|db| db.write(|tx| {
            let now = sweep_target(tx, clock(), Some(id), &mut deposits)?;
            let row = load(tx, id, caller)?;
            let active = holders_conn(tx, &row.repo, now)?;
            if let Some(reply) = claim_precheck(id, &row, &active)? {
                return Ok(ClaimSnapshot::Immediate(reply));
            }
            let sig = holder_signature(&active);
            Ok(ClaimSnapshot::Probe { repo: row.repo, git: row.git, active, sig })
        }))?;
        flush_deposits(deposits);
        let ClaimSnapshot::Probe { repo, git, active, sig } = snapshot else {
            let ClaimSnapshot::Immediate(reply) = snapshot else { unreachable!() };
            return Ok(reply);
        };
        let git_conflict = probe_git_conflict(&active, id, &git, explicit_probe, deadline)?;
        if let Some((holder, conflicts)) = git_conflict {
            return file_scope_conflict_reply(holder, &conflicts, "merge_tree");
        }
        let mut deposits = Vec::new();
        let outcome = access.with_ledger(|db| {
            db.write(|tx| {
                let now = sweep_target(tx, clock(), Some(id), &mut deposits)?;
                let row = load(tx, id, caller)?;
                let live = holders_conn(tx, &repo, now)?;
                if let Some(reply) = claim_precheck(id, &row, &live)? {
                    return Ok(Some(reply));
                }
                if (explicit_probe.is_some() || row.git.git_ref().is_some())
                    && (row.git != git || holder_signature(&live) != sig)
                {
                    return Ok(None);
                }
                Ok(Some(match grant(tx, id, by, now, caller)? {
                    Some(reply) => reply,
                    None => refused("not_claimable", id, &row)?,
                }))
            })
        })?;
        flush_deposits(deposits);
        if let Some(reply) = outcome { return Ok(reply); }
    }
    Err(Error::Conflict)
}

struct RawCandidate {
    id: String,
    repo: String,
    raw_scope: Option<String>,
    git: GitLoc,
}
struct OpenCandidate { id: String, repo: String, git: GitLoc }
enum ClaimNextSnapshot {
    Done(Reply),
    Probe {
        candidates: Vec<OpenCandidate>,
        busy: HashMap<String, Vec<Holder>>,
        deferred_parse_err: bool,
    },
}

fn find_leased_or_empty(
    tx: &Transaction, repo_filter: &Option<String>, slice: &Option<String>, caller: &Caller,
) -> Result<Reply> {
    let mut leased = tx.prepare(
        "SELECT id,repo,claim_owner_host,claim_worker_id,claim_expires_at FROM backlog_items
         WHERE claim_lease_id IS NOT NULL AND (?1 IS NULL OR repo=?1) AND (?2 IS NULL OR slice_id=?2)
         ORDER BY claim_expires_at,seq",
    )?;
    let mut rows = leased.query(params![repo_filter, slice])?;
    while let Some(r) = rows.next()? {
        if caller.sees(&r.get::<_, String>(1)?) {
            return held_by("already_claimed", &r.get::<_, String>(0)?, &r.get(2)?, &r.get(3)?, r.get(4)?);
        }
    }
    Ok((404, json!({"error": "no_open_task"})))
}

fn claim_next_access<A: LedgerAccess>(
    access: &mut A, repo_filter: Option<String>, slice: Option<String>,
    by: &Worker, caller: &Caller, clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<Reply> {
    let deadline = Instant::now() + Duration::from_secs(file_scope::TOTAL_PROBE_BUDGET_SECS);
    for _ in 0..MAX_CLAIM_PROBE_RETRIES {
        let mut deposits = Vec::new();
        let step = access.with_ledger(|db| {
            db.write(|tx| {
                let now = sweep(tx, clock(), &mut deposits)?;
                let scope_key = ledger_scope(tx);
                let now_ms = now.timestamp_millis();
                let mut stmt = tx.prepare(&format!(
                    "SELECT id,repo,file_scope,worktree,head_sha,branch,priority,seq FROM backlog_items AS q WHERE {OPEN}
                     AND (?1 IS NULL OR repo=?1) AND (?2 IS NULL OR slice_id=?2) ORDER BY priority,seq"
                ))?;
                let mut rows = stmt.query(params![repo_filter, slice])?;
                let mut visible: Vec<(String, i64, RawCandidate)> = Vec::new();
                while let Some(r) = rows.next()? {
                    let repo: String = r.get(1)?;
                    if !caller.sees(&repo) { continue; }
                    let cand = RawCandidate {
                        id: r.get(0)?,
                        repo,
                        raw_scope: r.get(2)?,
                        git: GitLoc { worktree: r.get(3)?, head_sha: r.get(4)?, branch: r.get(5)? },
                    };
                    visible.push((r.get(6)?, r.get(7)?, cand));
                }
                drop(rows);
                drop(stmt);
                let penalties = worker_penalties_with_pending(
                    &scope_key,
                    &by.host,
                    &by.id,
                    visible.iter().map(|(_, _, c)| c.id.as_str()),
                    now_ms,
                    &deposits,
                );
                let mut ranked: Vec<(f64, u8, i64, RawCandidate)> = visible
                    .into_iter()
                    .zip(penalties)
                    .map(|((priority, seq, cand), penalty)| {
                        (effective_item_score(&priority, penalty), priority_rank(&priority), seq, cand)
                    })
                    .collect();
                ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| (a.1, a.2).cmp(&(b.1, b.2))));

                let mut probe_list = Vec::new();
                let mut busy: HashMap<String, Vec<Holder>> = HashMap::new();
                let mut overlapped: Option<Reply> = None;
                let mut deferred_parse_err = false;
                for (_, _, _, raw) in ranked {
                    let scope = match file_scope::parse(raw.raw_scope) {
                        Ok(scope) => scope,
                        Err(err) if probe_list.is_empty() => return Err(err),
                        Err(_) => {
                            deferred_parse_err = true;
                            break;
                        }
                    };
                    if !busy.contains_key(&raw.repo) {
                        busy.insert(raw.repo.clone(), holders_conn(tx, &raw.repo, now)?);
                    }
                    let active = &busy[&raw.repo];
                    if let Some((holder, conflicts)) = find_static_conflict(active, &raw.id, &scope) {
                        if overlapped.is_none() {
                            overlapped = Some(file_scope_conflict_reply(holder, &conflicts, "file_scope")?);
                        }
                        continue;
                    }
                    let needs_git = raw.git.git_ref().is_some()
                        && active.iter().any(|h| h.id != raw.id && h.git.git_ref().is_some());
                    if !needs_git && probe_list.is_empty() {
                        if let Some(reply) = grant(tx, &raw.id, by, now, caller)? {
                            return Ok(ClaimNextSnapshot::Done(reply));
                        }
                        continue;
                    }
                    probe_list.push(OpenCandidate { id: raw.id, repo: raw.repo, git: raw.git });
                }
                if !probe_list.is_empty() {
                    return Ok(ClaimNextSnapshot::Probe {
                        candidates: probe_list,
                        busy,
                        deferred_parse_err,
                    });
                }
                Ok(ClaimNextSnapshot::Done(match overlapped {
                    Some(conflict) => conflict,
                    None => find_leased_or_empty(tx, &repo_filter, &slice, caller)?,
                }))
            })
        })?;
        flush_deposits(deposits);
        let ClaimNextSnapshot::Probe { candidates, busy, deferred_parse_err } = step else {
            let ClaimNextSnapshot::Done(reply) = step else { unreachable!() };
            return Ok(reply);
        };

        let (mut selected, mut overlapped, mut probe_failed) = (None, None, false);
        for cand in &candidates {
            let active = &busy[&cand.repo];
            match probe_git_conflict(active, &cand.id, &cand.git, None, deadline) {
                Ok(Some((holder, conflicts))) if overlapped.is_none() => {
                    overlapped = Some(file_scope_conflict_reply(holder, &conflicts, "merge_tree")?);
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    selected = Some((cand.id.clone(), cand.repo.clone(), cand.git.clone(), holder_signature(active)));
                    break;
                }
                Err(_) => probe_failed = true,
            }
        }

        let mut deposits = Vec::new();
        let outcome = access.with_ledger(|db| {
            db.write(|tx| {
                let now = sweep(tx, clock(), &mut deposits)?;
                if let Some((ref id, ref repo, ref snap_git, ref sig)) = selected {
                    let row = load(tx, id, caller)?;
                    let live = holders_conn(tx, repo, now)?;
                    if find_static_conflict(&live, id, &row.scope).is_some()
                        || (row.git.git_ref().is_some() && (row.git != *snap_git || holder_signature(&live) != *sig))
                    {
                        return Ok(None);
                    }
                    return grant(tx, id, by, now, caller);
                }
                if deferred_parse_err { return Err(Error::Unavailable); }
                if let Some(ref conflict) = overlapped { return Ok(Some(conflict.clone())); }
                if probe_failed { return Err(Error::Unavailable); }
                Ok(Some(find_leased_or_empty(tx, &repo_filter, &slice, caller)?))
            })
        })?;
        flush_deposits(deposits);
        if let Some(reply) = outcome { return Ok(reply); }
    }
    Err(Error::Conflict)
}

/// Runs lease operations via any `LedgerAccess` (`&mut Ledger` or `&Mutex<Ledger>`), ensuring git
/// probes run outside both SQLite `BEGIN IMMEDIATE` and `Mutex<Ledger>` when given a mutex.
pub(super) fn execute<A: LedgerAccess>(
    access: A, op: Op, id: Option<&str>, request: Value, caller: Caller, clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<Reply> {
    execute_staged(access, op, id, request, caller, clock, &())
}

/// `execute`, with `log` told about the changed item inside the write transaction.
pub(super) fn execute_staged<A: LedgerAccess>(
    mut access: A, op: Op, id: Option<&str>, mut request: Value, caller: Caller,
    clock: &dyn Fn() -> DateTime<Utc>, log: &dyn Staging,
) -> Result<Reply> {
    fn body<T: serde::de::DeserializeOwned>(request: Value) -> Result<T> {
        serde_json::from_value(request).map_err(|_| Error::Invalid)
    }
    let req_id = || id.ok_or(Error::Invalid);
    match op {
        Op::Claim => {
            let r: ClaimBacklogRequest = body(request)?;
            let by = Worker::new(&caller, r.host_id, r.worker_id, r.lease_ttl_s, log)?;
            claim_with_probe_access(&mut access, req_id()?, &by, &caller, clock, None)
        }
        Op::ClaimNext => {
            let r: ClaimNextBacklogRequest = body(request)?;
            let by = Worker::new(&caller, r.host_id, r.worker_id, r.lease_ttl_s, log)?;
            let repo = r.project_id.as_deref().map(normalize_repo).transpose()?;
            claim_next_access(&mut access, repo, r.slice_id, &by, &caller, clock)
        }
        _ => {
            let mut deposits = Vec::new();
            let reply = access.with_ledger(|db| {
                db.write(|tx| {
                    let now = sweep_target(tx, clock(), id, &mut deposits)?;
                    // Older workers omit the epoch but must still prove lease ownership.
                    if op != Op::SplitSlice && let Some(token) = fencing::take_fence(&mut request)? {
                        load(tx, req_id()?, &caller)?;
                        if let Some(stale) = fencing::stale_fence(tx, req_id()?, token)? { return Ok(stale); }
                    }
                    let prior = match id { Some(id) => log.image(tx, id)?, None => None };
                    let reply = match op {
                        Op::SplitSlice => split(tx, body(request)?, now, &caller),
                        Op::Heartbeat => heartbeat(tx, req_id()?, body(request)?, now, &caller),
                        Op::Release => release(tx, req_id()?, body(request)?, now, &caller, &mut deposits),
                        Op::Complete => complete(tx, req_id()?, body(request)?, now, &caller),
                        Op::Claim | Op::ClaimNext => unreachable!(),
                    }?;
                    if reply.0 == 200 && let Some(id) = id { log.stage(tx, id, prior, now)?; }
                    Ok(reply)
                })
            })?;
            flush_deposits(deposits);
            Ok(reply)
        }
    }
}

#[cfg(test)]
#[path = "distributed_claims_tests.rs"]
mod tests;
