//! Durable, file-locked deduplication ledger for stuck-turn watchdog escalations.
use super::{EscalationAction, EscalationPlan, MS_PER_SEC};
use crate::storage;
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

const MAX_TRACKED_ATTEMPTS: usize = 512;
const ATTEMPT_TTL_SECS: i64 = 24 * 60 * 60;
pub(super) const MAX_STATE_BYTES: usize = 256 * 1024;
const STATE_SCHEMA_VERSION: u32 = 1;
pub(super) const STATE_FILE: &str = "stuck-turn-watchdog.json";
pub(super) const LOCK_FILE: &str = "stuck-turn-watchdog.lock";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AttemptStatus {
    Pending,
    Sent,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttemptRecord {
    thread_id: String,
    action: EscalationAction,
    checkpoint_id: String,
    active_run_id: String,
    queued_run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bookmark_sha256: Option<String>,
    request_id: String,
    status: AttemptStatus,
    recorded_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerFile {
    schema_version: u32,
    #[serde(default)]
    attempts: Vec<AttemptRecord>,
}

impl Default for LedgerFile {
    fn default() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            attempts: Vec::new(),
        }
    }
}

impl LedgerFile {
    fn prune(&mut self, now_ms: i64) {
        let ttl_ms = ATTEMPT_TTL_SECS.saturating_mul(MS_PER_SEC);
        self.attempts
            .retain(|entry| now_ms.saturating_sub(entry.recorded_at_ms) <= ttl_ms);
        if self.attempts.len() > MAX_TRACKED_ATTEMPTS {
            let drop_count = self.attempts.len() - MAX_TRACKED_ATTEMPTS;
            self.attempts.drain(0..drop_count);
        }
    }

    fn is_duplicate(&self, plan: &EscalationPlan) -> bool {
        self.attempts.iter().any(|existing| {
            if existing.thread_id != plan.thread_id {
                return false;
            }
            let same_checkpoint = existing.checkpoint_id == plan.checkpoint_id;
            let same_active = existing.active_run_id == plan.active_run_id;
            let same_queued = existing.queued_run_id == plan.queued_run_id;
            let same_bookmark = plan
                .bookmark_sha256
                .as_deref()
                .is_some_and(|sha| existing.bookmark_sha256.as_deref() == Some(sha));
            match plan.action {
                EscalationAction::RestartFresh => {
                    existing.action == EscalationAction::RestartFresh
                        && (same_checkpoint || same_active || same_queued || same_bookmark)
                }
                EscalationAction::Steer => same_checkpoint || same_active || same_queued,
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettleOutcome {
    Sent,
    Uncertain,
    Release,
}

fn read_ledger(path: &Path) -> io::Result<LedgerFile> {
    if !storage::regular_exists_no_follow(path)? {
        return Ok(LedgerFile::default());
    }
    let bytes = storage::read(path, MAX_STATE_BYTES)?;
    let ledger: LedgerFile = serde_json::from_slice(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if ledger.schema_version != STATE_SCHEMA_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported stuck-turn watchdog ledger version",
        ));
    }
    Ok(ledger)
}

#[derive(Serialize)]
struct LedgerView<'a> {
    schema_version: u32,
    attempts: &'a [AttemptRecord],
}

fn write_ledger(path: &Path, ledger: &mut LedgerFile) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(ledger).map_err(io::Error::other)?;
    if bytes.len() > MAX_STATE_BYTES && !ledger.attempts.is_empty() {
        let mut lo = 1usize;
        let mut hi = ledger.attempts.len();
        let mut best = None;
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let candidate = serde_json::to_vec(&LedgerView {
                schema_version: ledger.schema_version,
                attempts: &ledger.attempts[mid..],
            })
            .map_err(io::Error::other)?;
            if candidate.len() <= MAX_STATE_BYTES {
                best = Some((mid, candidate));
                hi = mid - 1;
            } else {
                lo = mid + 1;
            }
        }
        if let Some((drop_count, fitted)) = best {
            ledger.attempts.drain(0..drop_count);
            bytes = fitted;
        }
    }
    if bytes.len() > MAX_STATE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "stuck-turn watchdog ledger exceeds size limit",
        ));
    }
    storage::atomic_private(path, &bytes)
}

pub(super) fn reserve_attempt(
    daemon_dir: &Path,
    plan: &EscalationPlan,
    now_ms: i64,
) -> io::Result<bool> {
    let _guard = storage::store_lock(&daemon_dir.join(LOCK_FILE))?;
    let path = daemon_dir.join(STATE_FILE);
    let mut ledger = read_ledger(&path)?;
    ledger.prune(now_ms);
    if ledger.is_duplicate(plan) {
        return Ok(false);
    }
    ledger.attempts.push(AttemptRecord {
        thread_id: plan.thread_id.clone(),
        action: plan.action,
        checkpoint_id: plan.checkpoint_id.clone(),
        active_run_id: plan.active_run_id.clone(),
        queued_run_id: plan.queued_run_id.clone(),
        bookmark_sha256: plan.bookmark_sha256.clone(),
        request_id: plan.request_id.clone(),
        status: AttemptStatus::Pending,
        recorded_at_ms: now_ms,
    });
    ledger.prune(now_ms);
    write_ledger(&path, &mut ledger)?;
    Ok(true)
}

pub(super) fn settle_attempt(
    daemon_dir: &Path,
    request_id: &str,
    outcome: SettleOutcome,
) -> io::Result<()> {
    let _guard = storage::store_lock(&daemon_dir.join(LOCK_FILE))?;
    let path = daemon_dir.join(STATE_FILE);
    let mut ledger = read_ledger(&path)?;
    match outcome {
        SettleOutcome::Sent => {
            if let Some(entry) = ledger
                .attempts
                .iter_mut()
                .rev()
                .find(|entry| entry.request_id == request_id)
            {
                entry.status = AttemptStatus::Sent;
            }
        }
        SettleOutcome::Uncertain => {
            if let Some(entry) = ledger
                .attempts
                .iter_mut()
                .rev()
                .find(|entry| entry.request_id == request_id)
            {
                entry.status = AttemptStatus::Uncertain;
            }
        }
        SettleOutcome::Release => {
            ledger.attempts.retain(|entry| {
                !(entry.request_id == request_id && entry.status == AttemptStatus::Pending)
            });
        }
    }
    write_ledger(&path, &mut ledger)
}
