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

#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod worker;

const JOURNAL: &str = "execution-journal.json";
const LOCK: &str = "execution-journal.lock";
const VERSION: u8 = 1;
const MAX_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const POLL: Duration = Duration::from_millis(10);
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

fn mutate<T>(
    dir: &Path,
    f: impl FnOnce(&mut Vec<Receipt>, i64) -> io::Result<(T, bool)>,
) -> io::Result<T> {
    storage::ensure_dir_no_reparse(dir)?;
    let _lock = lock_sidecar(&dir.join(LOCK), LOCK_WAIT, POLL)?;
    let path = dir.join(JOURNAL);
    let mut journal: Journal = match storage::read(&path, MAX_BYTES) {
        Ok(bytes) => {
            let value = fw_core::json::parse_strict(
                &bytes,
                fw_core::json::Limits {
                    max_bytes: MAX_BYTES,
                    ..Default::default()
                },
            )
            .map_err(|_| storage::invalid("invalid execution journal"))?;
            serde_json::from_value(value)?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Journal {
            version: VERSION,
            entries: vec![],
        },
        Err(e) => return Err(e),
    };
    let rows = &mut journal.entries;
    let mut keys = std::collections::HashSet::new();
    if journal.version != VERSION
        || rows.len() > MAX_TRACKED_REQUEST_IDS
        || rows.iter().any(|r| !r.valid() || !keys.insert(&r.key))
    {
        return Err(storage::invalid("invalid execution receipt"));
    }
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
        storage::atomic(&path, &bytes, None)?;
    }
    Ok(result)
}

// A built-in can run its CLI outside the delegate runner. Allow the entire
// scheduled CLI budget from the first observed death, even for old receipts.
const LOOP_ORPHAN_GRACE_MS: i64 =
    crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT.as_millis() as i64;

pub(crate) fn reconcile(dir: &Path) -> io::Result<()> {
    if !storage::regular_exists_no_follow(&dir.join(JOURNAL))? {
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

// Inline outcomes have no secondary index or reconciliation writer. Spill them
// by digest under the journal lock. Publish first so a crash can only leave
// two identical copies, never an unprotected retry.
fn overflow_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("execution-unknown-{key}.json"))
}

fn archived(dir: &Path, key: &str) -> io::Result<Option<Receipt>> {
    let bytes = match storage::read(&overflow_path(dir, key), MAX_BYTES) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let receipt: Receipt = serde_json::from_slice(&bytes)?;
    if receipt.key != key || !receipt.valid() || !inline_unknown(&receipt) {
        return Err(storage::invalid("invalid archived execution receipt"));
    }
    Ok(Some(receipt))
}

fn inline_unknown(r: &Receipt) -> bool {
    r.phase == Phase::OutcomeUnknown && !r.delegate && r.peer.is_none() && r.worker.is_none()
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
        dir: &Path, scope: &str, id: &str, payload: &impl Serialize,
    ) -> io::Result<Option<Admission>> {
        let key = digest(&(scope, id))?;
        let fingerprint = digest(payload)?;
        mutate(dir, |rows, _| Ok((previous(dir, rows, &key, &fingerprint)?, false)))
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
            // T3 uses its request digest as the execution root. Check the
            // mailbox once, lazily, before expiring any such confirmation.
            let mut pending = None;
            rows.retain(|r| {
                r.phase == Phase::OutcomeUnknown // Age cannot prove an effect did not happen.
                    || r.worker.as_ref().is_some_and(|w| !w.projected)
                    || r.finished_ms.is_none_or(|time| now.saturating_sub(time) < TTL_MS)
                    || (r.root == r.key && pending.get_or_insert_with(|| crate::t3_chat::pending_mailbox_keys(dir))
                        .as_ref().map_or(true, |keys| keys.contains(&r.key)))
            });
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
            if rows.len() >= MAX_TRACKED_REQUEST_IDS {
                let Some(index) = rows.iter().position(inline_unknown) else {
                    return Ok((Admission::Busy, false));
                };
                let row = rows.swap_remove(index);
                storage::atomic(&overflow_path(dir, &row.key), &serde_json::to_vec(&row)?, None)?;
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
            });
            Ok((Admission::New(ticket), true))
        })
    }

    pub fn bind_peer(&self, name: &str, port: u16, routing: Option<fw_contract::work::DelegateRouting>) -> io::Result<()> {
        mutate(&self.dir, |rows, _| {
            let row = self.owned(rows)?;
            if row.phase != Phase::Submitted || row.peer.is_some() || !row.delegate {
                return Err(storage::invalid("invalid peer claim"));
            }
            row.routing = routing;
            row.peer = Some((name.into(), port));
            Ok(((), true))
        })
    }

    /// Keep the same request reserved across a confirmed pre-launch rejection.
    pub(crate) fn unbind_rejected(&self, name: &str, port: u16) -> io::Result<()> {
        mutate(&self.dir, |rows, _| {
            let row = self.owned(rows)?;
            if row.phase != Phase::Submitted || row.peer.as_ref().is_none_or(|(n,p)| n != name || *p != port) {
                return Err(storage::invalid("peer claim changed"));
            }
            row.peer = None;
            row.routing = None;
            Ok(((), true))
        })
    }

    fn owned<'a>(&self, rows: &'a mut [Receipt]) -> io::Result<&'a mut Receipt> {
        rows.iter_mut().find(|row| row.key == self.key && row.owner.epoch == self.epoch)
            .ok_or_else(|| storage::invalid("execution claim lost"))
    }

    pub fn lookup(dir: &Path, receipt: &Receipt) -> Self {
        Self { dir: dir.into(), key: receipt.key.clone(), epoch: receipt.owner.epoch.clone() }
    }

    pub fn resolve_peer(self, status: u16) -> io::Result<()> {
        mutate(&self.dir, |rows, now| {
            let row = self.owned(rows)?;
            if row.peer.is_none() {
                return Err(storage::invalid("missing peer claim"));
            }
            if row.phase == Phase::Confirmed {
                return Ok(((), false));
            }
            row.phase = Phase::Confirmed;
            row.status = Some(status);
            row.finished_ms = Some(now.max(row.owner.heartbeat_ms));
            Ok(((), true))
        })
    }

    fn update(&self, next: Option<Phase>, status: Option<u16>, routing: Option<fw_contract::work::DelegateRouting>) -> io::Result<()> {
        mutate(&self.dir, |rows, now| {
            let i = rows
                .iter()
                .position(|r| {
                    r.key == self.key && r.owner.epoch == self.epoch && r.finished_ms.is_none()
                })
                .ok_or_else(|| storage::invalid("execution claim lost"))?;
            let Some(next) = next else {
                rows.remove(i);
                return Ok(((), true));
            };
            let r = &mut rows[i];
            let time = now.max(r.owner.heartbeat_ms);
            if r.phase != Phase::Submitted
                || !matches!(next, Phase::Confirmed | Phase::OutcomeUnknown)
            {
                return Err(storage::invalid("invalid execution transition"));
            }
            r.finished_ms = Some(time);
            r.phase = next;
            r.status = status;
            if routing.is_some() { r.routing = routing; }
            r.owner.heartbeat_ms = time;
            if !r.valid() {
                return Err(storage::invalid("invalid execution receipt"));
            }
            Ok(((), true))
        })
    }
    pub fn confirm(self, status: u16) -> io::Result<()> {
        self.confirm_routed(status, None)
    }
    pub fn confirm_routed(self, status: u16, routing: Option<fw_contract::work::DelegateRouting>) -> io::Result<()> {
        self.update(Some(Phase::Confirmed), Some(status), routing)
    }
    pub fn unknown(self) -> io::Result<()> {
        self.update(Some(Phase::OutcomeUnknown), None, None)
    }
    // Only when admission proves no effect was submitted.
    pub fn release(self) -> io::Result<()> {
        self.update(None, None, None)
    }
}
