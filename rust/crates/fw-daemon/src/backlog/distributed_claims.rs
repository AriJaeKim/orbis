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
fn file_scope_conflict_reply(
    holder: &Holder, conflicts: &[file_scope::ConflictEntry], source: &str,
) -> Result<Reply> {
    let conflicting_paths: Vec<&str> = conflicts.iter().map(|c| c.path.as_str()).collect();
    Ok((409, json!({
        "error": "file_scope_conflict", "id": holder.id, "claimed_by_host": holder.host,
        "worker_id": holder.worker, "expires_at": holder.expires.map(timestamp).transpose()?,
        "holder": {"id": holder.id, "claimed_by_host": holder.host, "worker_id": holder.worker},
        "conflicting_paths": conflicting_paths, "conflicts": conflicts, "conflict_source": source,
    })))
}
fn refused(code: &str, id: &str, row: &Row) -> Result<Reply> {
    Ok((409, json!({"error": code, "id": id, "status": row.status})))
}

/// Unfinished work with a file scope or git ref in one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Holder {
    id: String, host: Option<String>, worker: Option<String>, expires: Option<i64>,
    scope: Vec<String>, git: GitLoc,
}

/// Optional explicit git refs for pre-dispatch `git merge-tree --write-tree` conflict evaluation.
pub(super) struct GitProbeContext<'a> {
    pub(super) repo_path: &'a Path,
    pub(super) base_ref: &'a str,
    pub(super) candidate_ref: &'a str,
}

fn resolve_repo_path<'a>(a: Option<&'a str>, b: Option<&'a str>) -> Option<&'a Path> {
    a.map(Path::new).filter(|p| file_scope::is_git_checkout(p))
        .or_else(|| b.map(Path::new).filter(|p| file_scope::is_git_checkout(p)))
}

fn holders_conn(conn: &Connection, repo: &str) -> Result<Vec<Holder>> {
    let mut stmt = conn.prepare(
        "SELECT id,claim_owner_host,claim_worker_id,claim_expires_at,file_scope,worktree,head_sha,branch
         FROM backlog_items
         WHERE repo=? AND terminal_receipt_json IS NULL
         AND (status='in_progress' OR claim_lease_id IS NOT NULL)
         AND (file_scope IS NOT NULL OR head_sha IS NOT NULL OR branch IS NOT NULL)
         ORDER BY seq",
    )?;
    let mut rows = stmt.query([repo])?;
    let mut found = Vec::new();
    while let Some(r) = rows.next()? {
        found.push(Holder {
            id: r.get(0)?, host: r.get(1)?, worker: r.get(2)?, expires: r.get(3)?,
            scope: file_scope::parse(r.get(4)?)?,
            git: GitLoc { worktree: r.get(5)?, head_sha: r.get(6)?, branch: r.get(7)? },
        });
    }
    Ok(found)
}

type HolderSig = Vec<(String, Vec<String>, GitLoc)>;

fn holder_signature(active: &[Holder]) -> HolderSig {
    active.iter().map(|h| (h.id.clone(), h.scope.clone(), h.git.clone())).collect()
}

fn find_static_conflict<'a>(
    active: &'a [Holder], candidate_id: &str, candidate_scope: &[String],
) -> Option<(&'a Holder, Vec<file_scope::ConflictEntry>)> {
    let policy = file_scope::ConflictPolicy::trusted_policy();
    active.iter().filter(|h| h.id != candidate_id).find_map(|holder| {
        let conflicts = file_scope::find_conflicts_with_policy(&holder.scope, candidate_scope, policy);
        (!conflicts.is_empty()).then_some((holder, conflicts))
    })
}

type GitProbeHit<'a> = (&'a Holder, Vec<file_scope::ConflictEntry>);

fn probe_git_conflict<'a>(
    active: &'a [Holder],
    candidate_id: &str,
    candidate_git: &GitLoc,
    explicit_probe: Option<&GitProbeContext<'_>>,
    deadline: Instant,
) -> Result<Option<GitProbeHit<'a>>> {
    use file_scope::{MergeProbeError as Mpe, MergeTreeProbe as Mtp};
    let policy = file_scope::ConflictPolicy::trusted_policy();
    for holder in active.iter().filter(|h| h.id != candidate_id) {
        let Some(holder_ref) = holder.git.git_ref() else { continue };
        let (repo_dir, base_ref, cand_ref) = match explicit_probe {
            Some(ctx) => (ctx.repo_path, ctx.base_ref.to_owned(), ctx.candidate_ref),
            None => {
                let Some(cand_ref) = candidate_git.git_ref() else { continue };
                let Some(repo_dir) = resolve_repo_path(
                    candidate_git.worktree.as_deref(), holder.git.worktree.as_deref(),
                ) else {
                    if candidate_git.worktree.is_some() || holder.git.worktree.is_some() {
                        eprintln!(
                            "fw-daemon: skipping merge-tree probe for {candidate_id} vs {}: local git checkout unavailable",
                            holder.id
                        );
                    }
                    continue;
                };
                let base = match file_scope::resolve_merge_base_by(repo_dir, holder_ref, cand_ref, deadline) {
                    Ok(base) => base,
                    Err(err) => {
                        eprintln!("fw-daemon: merge-base probe failed for {candidate_id} vs {}: {err:?}", holder.id);
                        if matches!(err, Mpe::OutputTruncated | Mpe::GitTimedOut) {
                            return Err(Error::Unavailable);
                        }
                        continue;
                    }
                };
                (repo_dir, base, cand_ref)
            }
        };
        match file_scope::probe_merge_tree_conflicts_by(repo_dir, &base_ref, holder_ref, cand_ref, policy, deadline) {
            Ok(Mtp::Conflict { blocking, .. }) if !blocking.is_empty() => return Ok(Some((holder, blocking))),
            Ok(Mtp::Clean { .. } | Mtp::GeneratedOnly { .. }) => {}
            Ok(Mtp::Conflict { .. }) => return Err(Error::Unavailable),
            Err(err) => {
                eprintln!("fw-daemon: merge-tree probe failed for {candidate_id} vs {}: {err:?}", holder.id);
                if explicit_probe.is_some()
                    || matches!(err, Mpe::OutputTruncated | Mpe::EmptyConflictOutput | Mpe::GitTimedOut)
                {
                    return Err(Error::Unavailable);
                }
            }
        }
    }
    Ok(None)
}

/// Whether automatic refill must leave `id` alone.
/// Runs inside SQLite `BEGIN IMMEDIATE`, so it checks static policy scopes only (never spawns git).
pub(super) fn refill_conflict(tx: &Transaction, id: &str, _now: DateTime<Utc>) -> Result<bool> {
    let sql = format!("SELECT 1 FROM backlog_items AS q WHERE {OPEN} AND id=?1");
    if !tx.prepare(&sql)?.exists([id])? { return Ok(true); }
    let row = load(tx, id, &Caller::Local)?;
    let active = holders_conn(tx, &row.repo)?;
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
pub(super) fn sweep(tx: &Transaction, label: DateTime<Utc>) -> Result<DateTime<Utc>> {
    if schema::clock_due(tx)? || !tx.prepare("SELECT 1 FROM backlog_items WHERE claim_lease_id IS NOT NULL")?.exists([])? {
        schema::follow_clock(tx)?;
    }
    let now = lease_now(tx, label)?;
    let expired = tx
        .prepare("SELECT id FROM backlog_items WHERE claim_lease_id IS NOT NULL AND claim_expires_at<=?")?
        .query_map([now.timestamp_millis()], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in expired {
        reopen(tx, &id, now, "lease_expired")?;
    }
    Ok(now)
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
    if due { db.write(|tx| sweep(tx, now))?; }
    Ok(())
}
fn reopen(tx: &Transaction, id: &str, now: DateTime<Utc>, kind: &str) -> Result<()> {
    let stamp = now.to_rfc3339();
    event(tx, id, &stamp, kind)?;
    // A collector may have moved the task on, for example to in_review. Keep that.
    tx.execute(
        "UPDATE backlog_items SET status=CASE status WHEN 'in_progress' THEN 'todo' ELSE status END,
         claim_owner_host=NULL,claim_worker_id=NULL,claim_lease_id=NULL,claim_expires_at=NULL,updated_at=?
         WHERE id=? AND claim_lease_id IS NOT NULL",
        params![stamp, id],
    )?;
    Ok(())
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
    by.log.stage(tx, id, prior)?;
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
        let snapshot = access.with_ledger(|db| {
            sweep_expired(db, clock())?;
            let row = load(&db.0, id, caller)?;
            let active = holders_conn(&db.0, &row.repo)?;
            if let Some(reply) = claim_precheck(id, &row, &active)? {
                return Ok(ClaimSnapshot::Immediate(reply));
            }
            let sig = holder_signature(&active);
            Ok(ClaimSnapshot::Probe { repo: row.repo, git: row.git, active, sig })
        })?;
        let ClaimSnapshot::Probe { repo, git, active, sig } = snapshot else {
            let ClaimSnapshot::Immediate(reply) = snapshot else { unreachable!() };
            return Ok(reply);
        };
        let git_conflict = probe_git_conflict(&active, id, &git, explicit_probe, deadline)?;
        if let Some((holder, conflicts)) = git_conflict {
            return file_scope_conflict_reply(holder, &conflicts, "merge_tree");
        }
        let outcome = access.with_ledger(|db| {
            db.write(|tx| {
                let now = sweep(tx, clock())?;
                let row = load(tx, id, caller)?;
                let live = holders_conn(tx, &repo)?;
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
        if let Some(reply) = outcome { return Ok(reply); }
    }
    Err(Error::Conflict)
}

struct OpenCandidate { id: String, repo: String, scope: Vec<String>, git: GitLoc }
enum ClaimNextSnapshot {
    Done(Reply),
    Probe { candidates: Vec<OpenCandidate>, busy: HashMap<String, Vec<Holder>> },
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
        let step = access.with_ledger(|db| {
            db.write(|tx| {
                let now = sweep(tx, clock())?;
                let mut stmt = tx.prepare(&format!(
                    "SELECT id,repo,file_scope,worktree,head_sha,branch FROM backlog_items AS q WHERE {OPEN}
                     AND (?1 IS NULL OR repo=?1) AND (?2 IS NULL OR slice_id=?2) ORDER BY priority,seq"
                ))?;
                let mut rows = stmt.query(params![repo_filter, slice])?;
                let mut probe_list = Vec::new();
                let mut busy: HashMap<String, Vec<Holder>> = HashMap::new();
                let mut overlapped: Option<Reply> = None;
                while let Some(r) = rows.next()? {
                    let repo: String = r.get(1)?;
                    if !caller.sees(&repo) { continue; }
                    if !busy.contains_key(&repo) {
                        busy.insert(repo.clone(), holders_conn(tx, &repo)?);
                    }
                    let cand = OpenCandidate {
                        id: r.get(0)?, repo: repo.clone(), scope: file_scope::parse(r.get(2)?)?,
                        git: GitLoc { worktree: r.get(3)?, head_sha: r.get(4)?, branch: r.get(5)? },
                    };
                    let active = &busy[&repo];
                    if let Some((holder, conflicts)) = find_static_conflict(active, &cand.id, &cand.scope) {
                        if overlapped.is_none() {
                            overlapped = Some(file_scope_conflict_reply(holder, &conflicts, "file_scope")?);
                        }
                        continue;
                    }
                    let needs_git = cand.git.git_ref().is_some()
                        && active.iter().any(|h| h.id != cand.id && h.git.git_ref().is_some());
                    if !needs_git && probe_list.is_empty() {
                        if let Some(reply) = grant(tx, &cand.id, by, now, caller)? {
                            return Ok(ClaimNextSnapshot::Done(reply));
                        }
                        continue;
                    }
                    probe_list.push(cand);
                }
                if !probe_list.is_empty() {
                    return Ok(ClaimNextSnapshot::Probe { candidates: probe_list, busy });
                }
                Ok(ClaimNextSnapshot::Done(match overlapped {
                    Some(conflict) => conflict,
                    None => find_leased_or_empty(tx, &repo_filter, &slice, caller)?,
                }))
            })
        })?;
        let ClaimNextSnapshot::Probe { candidates, busy } = step else {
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

        let outcome = access.with_ledger(|db| {
            db.write(|tx| {
                let now = sweep(tx, clock())?;
                if let Some((ref id, ref repo, ref snap_git, ref sig)) = selected {
                    let row = load(tx, id, caller)?;
                    let live = holders_conn(tx, repo)?;
                    if find_static_conflict(&live, id, &row.scope).is_some()
                        || (row.git.git_ref().is_some() && (row.git != *snap_git || holder_signature(&live) != *sig))
                    {
                        return Ok(None);
                    }
                    return grant(tx, id, by, now, caller);
                }
                if let Some(ref conflict) = overlapped { return Ok(Some(conflict.clone())); }
                if probe_failed { return Err(Error::Unavailable); }
                Ok(Some(find_leased_or_empty(tx, &repo_filter, &slice, caller)?))
            })
        })?;
        if let Some(reply) = outcome { return Ok(reply); }
    }
    Err(Error::Conflict)
}

/// `Err` holds the refusal for a caller that does not have the live lease.
fn holding(tx: &Transaction, id: &str, lease: &str, caller: &Caller) -> Result<std::result::Result<Row, Reply>> {
    let row = load(tx, id, caller)?;
    // A leader that took this claim from the lease holds only its digest.
    let same = row.lease.as_deref()
        .is_some_and(|kept| if is_lease_digest(kept) { kept == lease_digest(lease) } else { kept == lease });
    if same && caller.holds(row.host.as_deref()) {
        return Ok(Ok(row));
    }
    let code = if row.terminal {
        "already_terminal"
    } else if row.lease.is_none() && last_lease_event(tx, id)?.as_deref() == Some("lease_expired") {
        "lease_expired"
    } else {
        "lease_mismatch"
    };
    refused(code, id, &row).map(Err)
}
fn last_lease_event(tx: &Transaction, id: &str) -> Result<Option<String>> {
    let sql = "SELECT event_kind FROM backlog_events WHERE item_id=? AND event_kind IN
        ('lease_claimed','lease_expired','lease_released','lease_force_released')
        ORDER BY event_id DESC LIMIT 1";
    Ok(tx.query_row(sql, [id], |r| r.get(0)).optional()?)
}

fn heartbeat(tx: &Transaction, id: &str, r: HeartbeatBacklogRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    let ttl = ttl_ms(r.extend_ttl_s)?;
    let lease = match holding(tx, id, &r.lease_id, caller)? {
        Ok(row) => row.lease,
        Err(reply) => return Ok(reply),
    };
    let at = now.timestamp_millis();
    let expires: i64 = tx.query_row(
        "UPDATE backlog_items SET claim_expires_at=max(claim_expires_at,?1)
         WHERE id=?2 AND claim_lease_id=?3 AND claim_expires_at>?4 RETURNING claim_expires_at",
        params![at + ttl, id, lease, at],
        |r| r.get(0),
    )?;
    Ok((200, json!({"ok": true, "id": id, "expires_at": timestamp(expires)?})))
}

fn release(tx: &Transaction, id: &str, r: ReleaseBacklogRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    if r.force {
        // The peer route refuses this first, with a clearer error.
        if !matches!(caller, Caller::Local) { return Err(Error::Invalid); }
        let row = load(tx, id, caller)?;
        if row.lease.is_none() { return refused("not_claimed", id, &row); }
        reopen(tx, id, now, "lease_force_released")?;
    } else {
        let lease = r.lease_id.ok_or(Error::Invalid)?;
        if let Err(reply) = holding(tx, id, &lease, caller)? { return Ok(reply); }
        reopen(tx, id, now, "lease_released")?;
    }
    Ok((200, json!({"ok": true, "item": caller.view(tx, id)?})))
}

fn complete(tx: &Transaction, id: &str, r: CompleteBacklogRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    if r.pr_url.as_deref().is_some_and(|url| {
        url.len() > MAX_PR_URL_BYTES
            || url.strip_prefix("https://").is_none_or(str::is_empty)
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
    }) || r.head_sha.as_deref().is_some_and(|sha| {
        !(7..=MAX_HEAD_SHA_BYTES).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    }) {
        return Err(Error::Invalid);
    }
    let row = match holding(tx, id, &r.lease_id, caller)? {
        Ok(row) => row,
        Err(reply) => return Ok(reply),
    };
    let holder = format!("{} on {}", row.worker.unwrap_or_default(), row.host.unwrap_or_default());
    // This is the worker's report, not merge evidence, so the receipt kind says so.
    let receipt = serde_json::to_string(&TerminalReceipt {
        kind: "completed_by_claim".into(),
        reference: r.pr_url.clone().or_else(|| r.head_sha.clone()).unwrap_or_else(|| holder.clone()),
        at: now,
        note: format!("Completed by {holder}"),
    })
    .map_err(|_| Error::Invalid)?;
    let stamp = now.to_rfc3339();
    let changed = tx.execute(
        "UPDATE backlog_items SET status='done',terminal_receipt_json=?1,claim_pr_url=?2,
         head_sha=coalesce(?3,head_sha),claim_owner_host=NULL,claim_worker_id=NULL,claim_lease_id=NULL,
         claim_expires_at=NULL,updated_at=?4
         WHERE id=?5 AND claim_lease_id=?6 AND claim_expires_at>?7 AND terminal_receipt_json IS NULL",
        params![receipt, r.pr_url, r.head_sha, stamp, id, row.lease, now.timestamp_millis()],
    )?;
    if changed != 1 { return Err(Error::Conflict); }
    event(tx, id, &stamp, "lease_completed")?;
    Ok((200, json!({"ok": true, "item": caller.view(tx, id)?})))
}

fn split(tx: &Transaction, r: SplitSliceRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    if !(1..=MAX_CHILDREN).contains(&r.children.len()) {
        return Err(Error::Invalid);
    }
    let asked = r.project_id.as_deref().map(normalize_repo).transpose()?;
    let parent = r.parent_id.as_deref().map(|id| load(tx, id, caller).map(|row| (id, row))).transpose()?;
    let (repo, slice, priority) = match parent {
        Some((id, row)) => {
            if asked.is_some_and(|repo| repo != row.repo) {
                return Err(Error::Invalid);
            }
            if row.lease.is_some() {
                return held_by("already_claimed", id, &row.host, &row.worker, row.expires);
            }
            let working = tx.prepare("SELECT 1 FROM refill_claims WHERE item_id=?")?.exists([id])?;
            if row.status != "todo" || working {
                return refused("not_claimable", id, &row);
            }
            // Children cannot be split, so a slice has one level.
            if row.child {
                return refused("split_too_deep", id, &row);
            }
            let (total, unfinished): (u32, u32) = tx.query_row(
                "SELECT count(*),count(*) FILTER (WHERE terminal_receipt_json IS NULL)
                 FROM backlog_items WHERE parent_id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            // A retry after a lost reply stops here instead of adding the children again.
            if unfinished > 0 {
                return refused("already_split", id, &row);
            }
            if total as usize + r.children.len() > MAX_CHILDREN {
                return refused("too_many_children", id, &row);
            }
            (row.repo, r.slice_id.or(row.slice).unwrap_or_else(|| id.into()), Some(row.priority))
        }
        None => (asked.ok_or(Error::Invalid)?, r.slice_id.ok_or(Error::Invalid)?, None),
    };
    if !caller.sees(&repo) {
        return Err(Error::Missing);
    }
    let stamp = now.to_rfc3339();
    let mut items = Vec::with_capacity(r.children.len());
    for child in r.children {
        let id = merge(tx, &Entry {
            repo: repo.clone(), title: child.title, priority: child.priority.or_else(|| priority.clone()),
            notes: child.notes, source: Some("slice_split".into()), slice_id: Some(slice.clone()),
            parent_id: r.parent_id.clone(), file_scope: child.file_scope, ..Entry::default()
        }, &stamp, "slice_split")?;
        items.push(caller.view(tx, &id)?);
    }
    Ok((200, json!({"ok": true, "slice_id": slice, "parent_id": r.parent_id, "items": items})))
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
        _ => access.with_ledger(|db| {
            db.write(|tx| {
                let now = sweep(tx, clock())?;
                if op != Op::SplitSlice && let Some(token) = fencing::take_fence(&mut request)? {
                    load(tx, req_id()?, &caller)?;
                    if let Some(stale) = fencing::stale_fence(tx, req_id()?, token)? { return Ok(stale); }
                }
                let prior = match id { Some(id) => log.image(tx, id)?, None => None };
                let reply = match op {
                    Op::SplitSlice => split(tx, body(request)?, now, &caller),
                    Op::Heartbeat => heartbeat(tx, req_id()?, body(request)?, now, &caller),
                    Op::Release => release(tx, req_id()?, body(request)?, now, &caller),
                    Op::Complete => complete(tx, req_id()?, body(request)?, now, &caller),
                    Op::Claim | Op::ClaimNext => unreachable!(),
                }?;
                if reply.0 == 200 && let Some(id) = id { log.stage(tx, id, prior)?; }
                Ok(reply)
            })
        }),
    }
}

#[cfg(test)]
#[path = "distributed_claims_tests.rs"]
mod tests;
