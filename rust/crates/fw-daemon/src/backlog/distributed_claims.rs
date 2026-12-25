//! Task leases for several computers. Runs only on Main, inside its write lock.
//!
//! A lease ID proves ownership, so only the claim response carries it. Lists,
//! events and conflict replies name the holder without it.
use super::*;
use fw_contract::backlog_claims::*;
use serde_json::{Value, json};

const MAX_WORKER_BYTES: usize = 128;
const MAX_HOST_BYTES: usize = 253;
const MAX_PR_URL_BYTES: usize = 1024;
/// Limit for one request, and for all children that one parent ever gets.
const MAX_CHILDREN: usize = 50;

/// An item that nobody works on. Leases, refill runs and unfinished children exclude it.
/// Callers sweep first, but the expiry test keeps this safe on its own. `?1` is now.
const OPEN: &str = "status='todo' AND terminal_receipt_json IS NULL
 AND (claim_lease_id IS NULL OR claim_expires_at<=?1)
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

struct Worker {
    host: String,
    id: String,
    ttl: i64,
}
impl Worker {
    fn new(caller: &Caller, host: Option<String>, id: String, ttl: Option<i64>) -> Result<Self> {
        let host = match caller {
            Caller::Local => host.or_else(sysinfo::System::host_name).ok_or(Error::Invalid)?,
            Caller::Peer { host, .. } => (*host).to_owned(),
        };
        Ok(Self { host: label(host, MAX_HOST_BYTES)?, id: label(id, MAX_WORKER_BYTES)?, ttl: ttl_ms(ttl)? })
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
    if !(MIN_LEASE_TTL_S..=MAX_LEASE_TTL_S).contains(&ttl) {
        return Err(Error::Invalid);
    }
    Ok(ttl * 1000)
}
pub(super) fn timestamp(ms: i64) -> Result<String> {
    Ok(DateTime::from_timestamp_millis(ms).ok_or(Error::Unavailable)?.to_rfc3339())
}

struct Row {
    repo: String,
    status: String,
    priority: String,
    child: bool,
    terminal: bool,
    slice: Option<String>,
    scope: Vec<String>,
    lease: Option<String>,
    host: Option<String>,
    worker: Option<String>,
    expires: Option<i64>,
}
fn load(tx: &Transaction, id: &str, caller: &Caller) -> Result<Row> {
    let (row, scope) = tx
        .query_row(
            "SELECT repo,status,priority,terminal_receipt_json IS NOT NULL,slice_id,claim_lease_id,
             claim_owner_host,claim_worker_id,claim_expires_at,file_scope,parent_id IS NOT NULL FROM backlog_items WHERE id=?",
            [id],
            |r| {
                Ok((
                    Row {
                        repo: r.get(0)?,
                        status: r.get(1)?,
                        priority: r.get(2)?,
                        child: r.get(10)?,
                        terminal: r.get(3)?,
                        slice: r.get(4)?,
                        scope: Vec::new(),
                        lease: r.get(5)?,
                        host: r.get(6)?,
                        worker: r.get(7)?,
                        expires: r.get(8)?,
                    },
                    r.get(9)?,
                ))
            },
        )
        .optional()?
        .filter(|(row, _): &(Row, _)| caller.sees(&row.repo))
        .ok_or(Error::Missing)?;
    Ok(Row { scope: file_scope::parse(scope)?, ..row })
}

type Reply = (u16, Value);

fn held_by(code: &str, id: &str, host: &Option<String>, worker: &Option<String>, expires: Option<i64>) -> Result<Reply> {
    Ok((409, json!({
        "error": code, "id": id, "claimed_by_host": host, "worker_id": worker,
        "expires_at": expires.map(timestamp).transpose()?,
    })))
}
fn refused(code: &str, id: &str, row: &Row) -> Result<Reply> {
    Ok((409, json!({"error": code, "id": id, "status": row.status})))
}

/// Unfinished work with a file scope in one repository.
struct Holder {
    id: String,
    host: Option<String>,
    worker: Option<String>,
    expires: Option<i64>,
    scope: Vec<String>,
}
fn holders(tx: &Transaction, repo: &str) -> Result<Vec<Holder>> {
    let mut stmt = tx.prepare(
        "SELECT id,claim_owner_host,claim_worker_id,claim_expires_at,file_scope FROM backlog_items
         WHERE repo=? AND terminal_receipt_json IS NULL AND file_scope IS NOT NULL
         AND (status='in_progress' OR claim_lease_id IS NOT NULL)",
    )?;
    let mut rows = stmt.query([repo])?;
    let mut found = Vec::new();
    while let Some(r) = rows.next()? {
        found.push(Holder {
            id: r.get(0)?,
            host: r.get(1)?,
            worker: r.get(2)?,
            expires: r.get(3)?,
            scope: file_scope::parse(r.get(4)?)?,
        });
    }
    Ok(found)
}

/// Whether automatic refill must leave `id` alone.
pub(super) fn refill_conflict(tx: &Transaction, id: &str, now: DateTime<Utc>) -> Result<bool> {
    let open = tx
        .prepare(&format!("SELECT 1 FROM backlog_items AS q WHERE {OPEN} AND id=?2"))?
        .exists(params![now.timestamp_millis(), id])?;
    if !open {
        return Ok(true);
    }
    let row = load(tx, id, &Caller::Local)?;
    Ok(holders(tx, &row.repo)?.iter().any(|h| h.id != id && file_scope::overlap(&h.scope, &row.scope)))
}

/// Reopens tasks whose lease ran out. The event keeps the last holder.
pub(super) fn sweep(tx: &Transaction, now: DateTime<Utc>) -> Result<()> {
    let expired = tx
        .prepare("SELECT id FROM backlog_items WHERE claim_lease_id IS NOT NULL AND claim_expires_at<=?")?
        .query_map([now.timestamp_millis()], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in expired {
        reopen(tx, &id, now, "lease_expired")?;
    }
    Ok(())
}
/// Skips the write lock when there is nothing to reopen.
pub(super) fn sweep_expired(db: &mut Ledger, now: DateTime<Utc>) -> Result<()> {
    let due = db.0
        .prepare("SELECT 1 FROM backlog_items WHERE claim_lease_id IS NOT NULL AND claim_expires_at<=?")?
        .exists([now.timestamp_millis()])?;
    if due { db.write(|tx| sweep(tx, now)) } else { Ok(()) }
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

fn new_lease_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(hex::encode(bytes))
}

/// The conditional update is the claim. One writer sees it change a row.
fn grant(tx: &Transaction, id: &str, by: &Worker, now: DateTime<Utc>, caller: &Caller) -> Result<Option<Reply>> {
    let lease = new_lease_id()?;
    let expires = now.timestamp_millis() + by.ttl;
    let stamp = now.to_rfc3339();
    let changed = tx.execute(
        &format!(
            "UPDATE backlog_items AS q SET status='in_progress',claim_lease_id=?3,claim_owner_host=?4,
             claim_worker_id=?5,claim_expires_at=?6,claim_pr_url=NULL,updated_at=?7 WHERE id=?2 AND {OPEN}"
        ),
        params![now.timestamp_millis(), id, lease, by.host, by.id, expires, stamp],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    event(tx, id, &stamp, "lease_claimed")?;
    Ok(Some((200, json!({
        "ok": true, "item": caller.view(tx, id)?, "lease_id": lease,
        "claimed_by_host": by.host, "worker_id": by.id, "expires_at": timestamp(expires)?,
    }))))
}

fn claim(tx: &Transaction, id: &str, by: &Worker, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    let row = load(tx, id, caller)?;
    if row.lease.is_some() {
        return held_by("already_claimed", id, &row.host, &row.worker, row.expires);
    }
    if row.terminal {
        return refused("already_terminal", id, &row);
    }
    if let Some(h) = holders(tx, &row.repo)?
        .iter()
        .find(|h| h.id != id && file_scope::overlap(&h.scope, &row.scope))
    {
        return held_by("file_scope_conflict", &h.id, &h.host, &h.worker, h.expires);
    }
    match grant(tx, id, by, now, caller)? {
        Some(reply) => Ok(reply),
        None => refused("not_claimable", id, &row),
    }
}

fn claim_next(
    tx: &Transaction, repo: Option<String>, slice: Option<String>, by: &Worker, now: DateTime<Utc>, caller: &Caller,
) -> Result<Reply> {
    let mut stmt = tx.prepare(&format!(
        "SELECT id,repo,file_scope FROM backlog_items AS q WHERE {OPEN}
         AND (?2 IS NULL OR repo=?2) AND (?3 IS NULL OR slice_id=?3) ORDER BY priority,seq"
    ))?;
    let mut rows = stmt.query(params![now.timestamp_millis(), repo, slice])?;
    let mut busy: HashMap<String, Vec<Holder>> = HashMap::new();
    let mut overlapped = None;
    while let Some(r) = rows.next()? {
        let (id, repo): (String, String) = (r.get(0)?, r.get(1)?);
        if !caller.sees(&repo) {
            continue;
        }
        let scope = file_scope::parse(r.get(2)?)?;
        if !busy.contains_key(&repo) {
            busy.insert(repo.clone(), holders(tx, &repo)?);
        }
        if let Some(h) = busy[&repo].iter().find(|h| file_scope::overlap(&h.scope, &scope)) {
            if overlapped.is_none() {
                overlapped = Some(held_by("file_scope_conflict", &h.id, &h.host, &h.worker, h.expires)?);
            }
            continue;
        }
        if let Some(reply) = grant(tx, &id, by, now, caller)? {
            return Ok(reply);
        }
    }
    // Open work exists, so its blocker is the reason. Another task's lease is not.
    if let Some(conflict) = overlapped {
        return Ok(conflict);
    }
    // Name the lease that ends first, so the caller knows when to ask again.
    let mut leased = tx.prepare(
        "SELECT id,repo,claim_owner_host,claim_worker_id,claim_expires_at FROM backlog_items
         WHERE claim_lease_id IS NOT NULL AND (?1 IS NULL OR repo=?1) AND (?2 IS NULL OR slice_id=?2)
         ORDER BY claim_expires_at,seq",
    )?;
    let mut rows = leased.query(params![repo, slice])?;
    while let Some(r) = rows.next()? {
        if caller.sees(&r.get::<_, String>(1)?) {
            return held_by("already_claimed", &r.get::<_, String>(0)?, &r.get(2)?, &r.get(3)?, r.get(4)?);
        }
    }
    Ok((404, json!({"error": "no_open_task"})))
}

/// `Err` holds the refusal for a caller that does not have the live lease.
fn holding(tx: &Transaction, id: &str, lease: &str, caller: &Caller) -> Result<std::result::Result<Row, Reply>> {
    let row = load(tx, id, caller)?;
    if row.lease.as_deref() == Some(lease) && caller.holds(row.host.as_deref()) {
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
    Ok(tx
        .query_row(
            "SELECT event_kind FROM backlog_events WHERE item_id=? AND event_kind IN
             ('lease_claimed','lease_expired','lease_released','lease_force_released')
             ORDER BY event_id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

fn heartbeat(tx: &Transaction, id: &str, r: HeartbeatBacklogRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    let ttl = ttl_ms(r.extend_ttl_s)?;
    if let Err(reply) = holding(tx, id, &r.lease_id, caller)? {
        return Ok(reply);
    }
    let at = now.timestamp_millis();
    let expires: i64 = tx.query_row(
        "UPDATE backlog_items SET claim_expires_at=max(claim_expires_at,?1)
         WHERE id=?2 AND claim_lease_id=?3 AND claim_expires_at>?4 RETURNING claim_expires_at",
        params![at + ttl, id, r.lease_id, at],
        |r| r.get(0),
    )?;
    Ok((200, json!({"ok": true, "id": id, "expires_at": timestamp(expires)?})))
}

fn release(tx: &Transaction, id: &str, r: ReleaseBacklogRequest, now: DateTime<Utc>, caller: &Caller) -> Result<Reply> {
    if r.force {
        // The peer route refuses this first, with a clearer error.
        if !matches!(caller, Caller::Local) {
            return Err(Error::Invalid);
        }
        let row = load(tx, id, caller)?;
        if row.lease.is_none() {
            return refused("not_claimed", id, &row);
        }
        reopen(tx, id, now, "lease_force_released")?;
    } else {
        let lease = r.lease_id.ok_or(Error::Invalid)?;
        if let Err(reply) = holding(tx, id, &lease, caller)? {
            return Ok(reply);
        }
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
        params![receipt, r.pr_url, r.head_sha, stamp, id, r.lease_id, now.timestamp_millis()],
    )?;
    if changed != 1 {
        return Err(Error::Conflict);
    }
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
            repo: repo.clone(),
            title: child.title,
            priority: child.priority.or_else(|| priority.clone()),
            notes: child.notes,
            source: Some("slice_split".into()),
            slice_id: Some(slice.clone()),
            parent_id: r.parent_id.clone(),
            file_scope: child.file_scope,
            ..Entry::default()
        }, &stamp, "slice_split")?;
        items.push(caller.view(tx, &id)?);
    }
    Ok((200, json!({"ok": true, "slice_id": slice, "parent_id": r.parent_id, "items": items})))
}

/// `clock` is read after the write lock is held, so a wait cannot revive a lease.
/// A 409 commits, because the sweep before it may have reopened other tasks.
pub(super) fn execute(
    db: &mut Ledger, op: Op, id: Option<&str>, request: Value, caller: Caller, clock: &dyn Fn() -> DateTime<Utc>,
) -> Result<Reply> {
    fn body<T: serde::de::DeserializeOwned>(request: Value) -> Result<T> {
        serde_json::from_value(request).map_err(|_| Error::Invalid)
    }
    let id = || id.ok_or(Error::Invalid);
    db.write(|tx| {
        let now = clock();
        sweep(tx, now)?;
        match op {
            Op::SplitSlice => split(tx, body(request)?, now, &caller),
            Op::Claim => {
                let r: ClaimBacklogRequest = body(request)?;
                let by = Worker::new(&caller, r.host_id, r.worker_id, r.lease_ttl_s)?;
                claim(tx, id()?, &by, now, &caller)
            }
            Op::ClaimNext => {
                let r: ClaimNextBacklogRequest = body(request)?;
                let by = Worker::new(&caller, r.host_id, r.worker_id, r.lease_ttl_s)?;
                let repo = r.project_id.as_deref().map(normalize_repo).transpose()?;
                claim_next(tx, repo, r.slice_id, &by, now, &caller)
            }
            Op::Heartbeat => heartbeat(tx, id()?, body(request)?, now, &caller),
            Op::Release => release(tx, id()?, body(request)?, now, &caller),
            Op::Complete => complete(tx, id()?, body(request)?, now, &caller),
        }
    })
}

#[cfg(test)]
#[path = "distributed_claims_tests.rs"]
mod tests;
