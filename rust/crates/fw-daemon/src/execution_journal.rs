//! Bounded, redacted write-ahead receipts. No prompts, replies or raw client keys.
//! Only a positive death/reuse probe permits orphan recovery. A slow provider
//! can outlive any heartbeat interval, so time alone cannot authorize a replay.
use crate::{
    storage,
    threads::{MAX_TRACKED_REQUEST_IDS, REQUEST_ID_DEDUP_TTL_SECS},
};
use chrono::Utc;
use fw_core::storage::{
    LOCK_WAIT, lock_sidecar, own_start_time_s, process_start_time_s, start_time_mismatch,
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

mod archive;
mod prune;
#[cfg(test)]
pub(crate) mod state_store_tests;
#[cfg(test)]
pub(crate) mod prune_tests;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod worker;
use crate::token_economics::state_store;
use archive::{archived, write_archived};
use prune::overflow_path;

const JOURNAL: &str = "execution-journal.json";
const LOCK: &str = "execution-journal.lock";
const VERSION: u8 = 1;
const MAX_BYTES: usize = 2 * 1024 * 1024;
pub(crate) use fw_core::daemon_fs::STORE_LOCK_POLL as POLL;
/// One reply to one T3 request. T3 can keep a request open for days, so these rows are pinned.
pub(crate) const T3_REPLY_SCOPE: &str = "t3-runtime-respond-v1";
const TTL_MS: i64 = Duration::from_secs(REQUEST_ID_DEDUP_TTL_SECS).as_millis() as i64;

pub(crate) fn digest(value: &impl Serialize) -> io::Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

pub(crate) fn schedule_root(occurrence: &str) -> String {
    use sha2::{Digest, Sha256};
    const ROOT_BYTES: usize = 24;
    format!(
        "sched-{}",
        hex::encode(&Sha256::digest(occurrence.as_bytes())[..ROOT_BYTES])
    )
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Owner {
    pub pid: u32,
    pub start_s: Option<u64>,
    pub epoch: String,
    pub heartbeat_ms: i64,
}

impl Owner {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            pid: std::process::id(),
            start_s: own_start_time_s(),
            epoch: storage::nonce()?,
            heartbeat_ms: Utc::now().timestamp_millis(),
        })
    }

    pub fn gone(&self) -> bool {
        fw_core::storage::process_dead(self.pid)
            || start_time_mismatch(self.start_s, process_start_time_s(self.pid))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Prepared,
    Submitted,
    Confirmed,
    OutcomeUnknown,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Receipt {
    key: String,
    fingerprint: String,
    pub root: String,
    pub phase: Phase,
    pub status: Option<u16>,
    owner: Owner,
    prepared_ms: i64,
    submitted_ms: Option<i64>,
    finished_ms: Option<i64>,
    loop_key: Option<String>,
    #[serde(default)]
    delegate: bool,
    orphaned_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<fw_contract::work::DelegateRouting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<(String, u16)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<Box<worker::Assignment>>,
    /// Age never expires this row. Only [`Ticket::unpin`] ends the guarantee.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
}

impl Receipt {
    fn valid(&self) -> bool {
        let digest_ok = |s: &str| blake3::Hash::from_hex(s).is_ok_and(|h| h.to_hex().as_str() == s);
        digest_ok(&self.key)
            && digest_ok(&self.fingerprint)
            && self.loop_key.as_deref().is_none_or(digest_ok)
            && self.worker.as_ref().is_none_or(|worker| {
                !self.delegate && self.peer.is_none()
                    && crate::model_registry::valid_id(&worker.model)
                    && worker.worker_id.as_deref().is_none_or(worker::valid_worker_id)
                    && worker.outcome.as_ref().is_none_or(|outcome| {
                        worker.worker_id.is_some() && outcome.valid()
                            && self.status == Some(outcome.http_status)
                    })
                    && match (&worker.outcome, self.phase) {
                        (None, Phase::Confirmed) => false,
                        (Some(_), Phase::Confirmed) => true,
                        (Some(outcome), Phase::OutcomeUnknown) => outcome.http_status == 502,
                        (outcome, _) => outcome.is_none(),
                    }
                    && (!worker.projected || worker.outcome.is_some())
            })
            && crate::threads::validate_id(&self.root).is_ok()
            && self.owner.pid != 0
            && !self.owner.epoch.is_empty()
            && self.prepared_ms > 0
            && self.owner.heartbeat_ms >= self.prepared_ms
            && self.submitted_ms.is_none_or(|t| t >= self.prepared_ms)
            && self
                .finished_ms
                .is_none_or(|t| t >= self.submitted_ms.unwrap_or(self.prepared_ms))
            && match self.phase {
                Phase::Prepared => {
                    self.submitted_ms.is_none()
                        && self.finished_ms.is_none()
                        && self.status.is_none()
                }
                Phase::Submitted => {
                    self.submitted_ms.is_some()
                        && self.finished_ms.is_none()
                        && self.status.is_none()
                }
                Phase::Confirmed => {
                    self.submitted_ms.is_some()
                        && self.finished_ms.is_some()
                        && self.status.is_some_and(|s| (100..600).contains(&s))
                }
                Phase::OutcomeUnknown => {
                    self.submitted_ms.is_some()
                        && self.finished_ms.is_some()
                        && (self.status.is_none()
                            || (self.status == Some(502)
                                && self.worker.as_ref().is_some_and(|w| w.outcome.is_some())))
                }
            }
    }
}

#[derive(Deserialize, Serialize)]
struct Journal {
    version: u8,
    entries: Vec<Receipt>,
}

fn journal_exists(dir: &Path) -> io::Result<bool> {
    Ok(storage::regular_exists_no_follow(&dir.join(JOURNAL))?
        || storage::regular_exists_no_follow(&dir.join(archive::DB))?)
}

fn decode_journal(bytes: &[u8]) -> io::Result<Journal> {
    let value = fw_core::json::parse_strict(
        bytes,
        fw_core::json::Limits {
            max_bytes: MAX_BYTES,
            ..Default::default()
        },
    )
    .map_err(|_| storage::invalid("invalid execution journal"))?;
    let journal: Journal = serde_json::from_value(value)?;
    let mut keys = std::collections::HashSet::new();
    if journal.version != VERSION
        || journal.entries.len() > MAX_TRACKED_REQUEST_IDS
        || journal.entries.iter().any(|r| !r.valid() || !keys.insert(&r.key))
    {
        return Err(storage::invalid("invalid execution receipt"));
    }
    Ok(journal)
}

fn expired_worker(row: &Receipt, at: i64) -> bool {
    !row.pinned && row.phase == Phase::Confirmed && row.worker.is_some()
        && row.status != Some(502)
        && row.finished_ms.is_some_and(|t| at.saturating_sub(t) >= TTL_MS)
}

// A rollback writer may have finished and spilled this submission at a
// different time than our deterministic crash recovery would choose.
fn spilled_submission(dir: &Path, prior: &Receipt) -> io::Result<bool> {
    if prior.phase != Phase::Submitted || prior.delegate || prior.peer.is_some() || prior.worker.is_some() {
        return Ok(false);
    }
    let Some(bytes) = state_store::legacy(&overflow_path(dir, &prior.key), MAX_BYTES)? else {
        return Ok(false);
    };
    Ok(serde_json::from_slice::<Receipt>(&bytes).is_ok_and(|row| {
        row.valid() && inline_unknown(&row) && row.key == prior.key
            && row.fingerprint == prior.fingerprint && row.root == prior.root
            && row.prepared_ms == prior.prepared_ms && row.submitted_ms == prior.submitted_ms
            && row.owner.epoch == prior.owner.epoch
    }))
}

fn journal_successor(dir: &Path, old: &Journal, new: &Journal) -> io::Result<state_store::Successor> {
    use state_store::Successor;
    let now = Utc::now().timestamp_millis();
    let mut retain = prune::retain_claim(dir, now);
    let rows: std::collections::HashMap<_, _> =
        new.entries.iter().map(|row| (&row.key, row)).collect();
    let mut recovered = Vec::new();
    for prior in &old.entries {
        let Some(row) = rows.get(&prior.key) else {
            if !retain(prior) {
                continue;
            }
            if prior.pinned || prior.phase == Phase::OutcomeUnknown {
                // The snapshot already holds the archive DB write lock. Check
                // the v0.9 spill directly instead of nesting archived().
                if prior.pinned || !archive::matching_spill(dir, prior)? {
                    recovered.push(prior.clone());
                }
                continue;
            }
            // The rollback writer can project a completed worker and then
            // prune it. A 502 still represents an unresolved launch.
            if expired_worker(prior, now) || spilled_submission(dir, prior)? {
                continue;
            }
            if prior.finished_ms.is_some() {
                return Ok(Successor::Reject);
            }
            // A v0.9 release leaves no proof that dispatch never happened.
            // Preserve the claim across restarts and subsequent downgrades.
            let mut claim = prior.clone();
            claim.phase = Phase::OutcomeUnknown;
            let submitted = *claim.submitted_ms.get_or_insert(claim.prepared_ms);
            // Keep a retry identical if a spill was published before a crash.
            claim.finished_ms = Some(claim.owner.heartbeat_ms.max(submitted));
            recovered.push(claim);
            continue;
        };
        // A pruned key can name an entirely new execution.
        let settled_by_legacy = !prior.pinned
            && (prior.phase == Phase::Submitted
                || (prior.phase == Phase::OutcomeUnknown
                    && (prior.peer.is_some() || prior.worker.is_some())))
            && row.prepared_ms.saturating_sub(prior.prepared_ms) >= TTL_MS;
        if row.prepared_ms > prior.prepared_ms
            && (!retain(prior) || settled_by_legacy || expired_worker(prior, row.prepared_ms))
        {
            continue;
        }
        if row.fingerprint != prior.fingerprint
            || row.root != prior.root
            || row.prepared_ms != prior.prepared_ms
            || row.owner.epoch != prior.owner.epoch
            || row.owner.heartbeat_ms < prior.owner.heartbeat_ms
            || prior.submitted_ms.is_some_and(|t| row.submitted_ms != Some(t))
            || prior.finished_ms.is_some_and(|t| {
                if prior.phase == Phase::OutcomeUnknown
                    && (row.phase == Phase::Confirmed
                        || (row.phase == Phase::OutcomeUnknown && prior.status.is_none()
                            && row.status == Some(502)))
                {
                    return row.finished_ms < Some(t)
                        || !(prior.peer.is_some() && prior.peer == row.peer
                            || worker::reported(prior, row));
                }
                row.finished_ms != Some(t) || row.phase != prior.phase || row.status != prior.status
            })
        {
            return Ok(Successor::Reject);
        }
    }
    if recovered.is_empty() {
        return Ok(Successor::Accept);
    }
    let mut entries = new.entries.clone();
    entries.extend(recovered);
    if entries.len() > MAX_TRACKED_REQUEST_IDS {
        entries.retain(retain);
    }
    // The snapshot owns the SQLite writer. Publish v0.9 spills first, just
    // like a rollback writer. archived() imports them on the next lookup.
    let mut journal = Journal { version: VERSION, entries };
    loop {
        if journal.entries.len() <= MAX_TRACKED_REQUEST_IDS {
            let bytes = serde_json::to_vec(&journal)?;
            if bytes.len() <= MAX_BYTES {
                return Ok(Successor::Repair(bytes));
            }
        }
        let Some(index) = journal.entries.iter().rposition(|r| !r.pinned && inline_unknown(r)) else {
            return Ok(Successor::Reject);
        };
        let claim = journal.entries.swap_remove(index);
        let path = overflow_path(dir, &claim.key);
        if storage::regular_exists_no_follow(&path)? {
            if !archive::matching_spill(dir, &claim)? {
                return Ok(Successor::Reject);
            }
        } else {
            storage::atomic_private(&path, &serde_json::to_vec(&claim)?)?;
        }
    }
}

fn mutate<T>(
    dir: &Path,
    f: impl FnOnce(&mut Vec<Receipt>, i64) -> io::Result<(T, bool)>,
) -> io::Result<T> {
    storage::ensure_dir_no_reparse(dir)?;
    let _lock = lock_sidecar(&dir.join(LOCK), LOCK_WAIT, POLL)?;
    let path = dir.join(JOURNAL);
    let database = dir.join(archive::DB);
    // Import legacy spills before the active snapshot can stamp the shared schema.
    if !storage::regular_exists_no_follow(&database)? {
        archive::migrate(dir)?;
    }
    let mut journal = state_store::snapshot(
        &database,
        &path,
        MAX_BYTES,
        decode_journal,
        |old, new| journal_successor(dir, old, new),
    )?
    .unwrap_or(Journal {
        version: VERSION,
        entries: vec![],
    });
    let rows = &mut journal.entries;
    // Version 1 used to record these reports as confirmed. Recover the
    // unresolved state before a prepare can prune them by age.
    let mut normalized = false;
    for row in rows.iter_mut() {
        if row.phase == Phase::Confirmed && row.status == Some(502) && row.worker.is_some() {
            row.phase = Phase::OutcomeUnknown;
            normalized = true;
        }
    }
    let now = Utc::now().timestamp_millis();
    let (result, changed) = f(rows, now)?;
    if changed || normalized {
        let bytes = serde_json::to_vec(&journal)?;
        if bytes.len() > MAX_BYTES {
            return Err(storage::invalid("execution journal full"));
        }
        state_store::publish(&database, &path, &bytes)?;
    }
    Ok(result)
}

// A built-in can run its CLI outside the delegate runner. Allow the entire
// scheduled CLI budget from the first observed death, even for old receipts.
const LOOP_ORPHAN_GRACE_MS: i64 =
    crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as i64;

/// Cheap check whether any journal file, unknown-archive DB, or (when requested)
/// legacy overflow spill exists on disk, avoiding lock acquisition and `read_dir`
/// when the daemon is completely idle.
pub(crate) fn has_outstanding_work(dir: &Path, check_legacy_spills: bool) -> io::Result<bool> {
    if journal_exists(dir)? {
        return Ok(true);
    }
    if check_legacy_spills && dir.is_dir() {
        storage::verify_dir_no_reparse(dir)?;
        return archive::has_legacy_spills(dir);
    }
    Ok(false)
}

pub(crate) fn reconcile(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        let _lock = lock_sidecar(&dir.join(LOCK), LOCK_WAIT, POLL)?;
        archive::migrate(dir)?;
    }
    if !journal_exists(dir)? {
        return Ok(());
    }
    mutate(dir, |rows, now| {
        let mut changed = false;
        rows.retain_mut(|r| {
            if r.finished_ms.is_some() {
                return true;
            }
            // T3 runs outside this daemon. Only its host can attest whether a
            // prepared transport was used or whether the worker has finished.
            if r.worker.is_some() {
                return true;
            }
            if r.owner.gone() {
                if r.phase == Phase::Prepared {
                    changed = true;
                    return false;
                }
                if r.loop_key.is_some() {
                    if r.orphaned_ms.is_none() {
                        r.orphaned_ms = Some(now);
                        changed = true;
                    }
                    if now.saturating_sub(r.orphaned_ms.unwrap_or(now)) < LOOP_ORPHAN_GRACE_MS {
                        return true;
                    }
                }
                changed = true;
                r.phase = Phase::OutcomeUnknown;
                r.finished_ms = Some(now.max(r.owner.heartbeat_ms));
            } else if r.owner.pid == std::process::id() && now > r.owner.heartbeat_ms {
                r.owner.heartbeat_ms = now;
                changed = true;
            }
            true
        });
        Ok(((), changed))
    })?;
    worker::project(dir)
}

#[derive(Debug)]
pub(crate) enum Admission {
    New(Ticket),
    Replay(Box<Receipt>),
    Conflict,
    Busy,
}

#[derive(Debug)]
pub(crate) struct Ticket {
    dir: PathBuf,
    key: String,
    epoch: String,
}

fn inline_unknown(r: &Receipt) -> bool {
    r.phase == Phase::OutcomeUnknown && !r.delegate && r.peer.is_none() && r.worker.is_none()
}

/// Fail closed: keep a local delegate receipt past the 5-minute replay TTL
/// while its delegate record is still active (non-terminal) or unreadable.
fn local_delegate_active(dir: &Path, root: &str) -> bool {
    if crate::threads::validate_id(root).is_err() {
        return false;
    }
    let delegates_dir = dir.join("sessions").join("delegates");
    if storage::verify_dir_no_reparse(&delegates_dir).is_err() {
        return true;
    }
    let path = delegates_dir.join(format!("{root}.json"));
    let bytes = match storage::read(&path, crate::threads::MAX_DELEGATE_FILE_BYTES) {
        Ok(bytes) => bytes,
        // Placement confirms only after create_delegate_locked persists the run.
        // Unfinished and unknown claims are retained before this lookup, so a
        // missing file here is an absent record after confirmation and TTL.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    crate::threads::ThreadStore::delegate_record_active(root, &bytes)
}

// Lookup never creates a new claim. An explicit recovery attempt can read a
// receipt beyond its normal retention window if it has not been pruned yet.
fn previous(
    dir: &Path, rows: &[Receipt], key: &str, fingerprint: &str,
) -> io::Result<Option<Admission>> {
    let row = rows.iter().find(|row| row.key == key).cloned()
        .map_or_else(|| archived(dir, key), |row| Ok(Some(row)))?;
    Ok(row.map(|row| {
        if row.fingerprint == fingerprint {
            Admission::Replay(Box::new(row))
        } else {
            Admission::Conflict
        }
    }))
}

impl Ticket {
    pub(crate) fn prior_receipt(
        dir: &Path,
        scope: &str,
        id: &str,
        payload: &impl Serialize,
    ) -> io::Result<Option<Admission>> {
        let key = digest(&(scope, id))?;
        let fingerprint = digest(payload)?;
        mutate(dir, |rows, _| {
            Ok((previous(dir, rows, &key, &fingerprint)?, false))
        })
    }

    /// Lock covers both comparison and reservation across daemon instances.
    /// Never evict an active claim or an unexpired idempotency guarantee.
    pub fn begin_submitted(
        dir: &Path,
        scope: &str,
        id: &str,
        payload: &impl Serialize,
        root: &str,
        loop_id: Option<&str>,
    ) -> io::Result<Admission> {
        crate::threads::validate_id(root)
            .map_err(|_| storage::invalid("invalid execution root"))?;
        let key = digest(&(scope, id))?;
        let fingerprint = digest(payload)?;
        let loop_key = loop_id.map(|id| digest(&id)).transpose()?;
        let mut owner = Owner::new()?;
        mutate(dir, |rows, now| {
            rows.retain(prune::retain_claim(dir, now));
            if let Some(prior) = previous(dir, rows, &key, &fingerprint)? {
                return Ok((prior, false));
            }
            if scope == worker::SCOPE
                && let Some(row) = rows.iter().find(|r| {
                    r.phase == Phase::OutcomeUnknown
                        && r.status == Some(502)
                        && r.worker.is_some()
                        && r.fingerprint == fingerprint
                })
            {
                return Ok((Admission::Replay(Box::new(row.clone())), false));
            }
            // A delegate ID is global, even across parent scopes. Check under
            // the same lock as insertion, after allowing exact-key replay.
            let delegate = scope.starts_with("delegate/");
            if delegate && rows.iter().any(|r| r.delegate && r.root == root) {
                return Ok((Admission::Conflict, false));
            }
            if loop_key.is_some()
                && rows
                    .iter()
                    .any(|r| r.loop_key == loop_key && r.finished_ms.is_none())
            {
                return Ok((Admission::Busy, false));
            }
            if rows.len() >= MAX_TRACKED_REQUEST_IDS && !prune::make_room(dir, rows)? {
                return Ok((Admission::Busy, false));
            }
            let ticket = Ticket {
                dir: dir.into(),
                key: key.clone(),
                epoch: owner.epoch.clone(),
            };
            owner.heartbeat_ms = now;
            rows.push(Receipt {
                key,
                fingerprint,
                root: root.into(),
                phase: Phase::Submitted,
                status: None,
                owner,
                prepared_ms: now,
                submitted_ms: Some(now),
                finished_ms: None,
                loop_key,
                delegate,
                orphaned_ms: None,
                peer: None,
                routing: None,
                worker: None,
                pinned: scope == T3_REPLY_SCOPE,
            });
            Ok((Admission::New(ticket), true))
        })
    }
}

include!("execution_journal/tickets.rs");
