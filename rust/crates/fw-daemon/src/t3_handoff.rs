//! Source grants exactly one standby the next epoch after confirmed T3 archival.
//! A missing heartbeat is never evidence of a stop. Only local users can arm auto.
#![forbid(unsafe_code)]
use crate::{portable_handoff::peer_text, storage, t3_chat, workload_balancer::tailnet_name};
use serde::{Deserialize, Serialize};
use std::path::Path;

mod runtime;
mod sidecar;
mod view;
mod watermark;
pub(crate) use runtime::{shutdown, start};
pub(crate) use view::{ViewCache, action, receive, reload, view};
#[cfg(test)]
pub(crate) mod tests;

const FILE: &str = "t3-handoff-checkpoints.json";
const LOCK: &str = "t3-handoff-checkpoints.lock";
const MAX_BYTES: usize = 512 * 1024;
const MAX_ROWS: usize = 64;
const FINISHED_TTL_SECS: i64 = 30 * 24 * 60 * 60;
pub(crate) const SUMMARY_BYTES: usize = 4096;
pub(crate) const TITLE_BYTES: usize = 160;
const INVALID: &str = "invalid_t3_checkpoint";
const STALE: &str = "stale_t3_epoch";
const UNAVAILABLE: &str = "t3_store_unavailable";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Checkpoint {
    pub source_node: String,
    pub source_thread_id: String,
    pub title: String,
    pub repo_remote_url: String,
    pub branch: String,
    pub head_sha: String,
    pub handoff_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ml_tainted: bool,
    pub auto_failover: bool,
    pub epoch: u64,
    pub active_node: String,
    pub tombstone_target_node: Option<String>,
    pub resumed_thread_id: Option<String>,
    pub updated_at_secs: i64,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub checkpoint: Checkpoint,
    pub standby: String,
    // Derived from the authenticated direction on receipt, never trusted from the wire.
    originated_here: bool,
    #[serde(default)]
    stopping: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    snapshot_pending: bool,
    #[serde(default)]
    pending_project: Option<String>,
    // Local outbox, committed atomically with the confirmed launch ID.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    profile_pending: bool,
    // Local delivery state, never sent to a peer (see `wire`).
    // The source has no acknowledgement of the first publication yet.
    #[serde(default, skip_serializing)]
    unacked: bool,
    // The standby's completed receipt reached the source.
    #[serde(default, skip_serializing)]
    receipt_acked: bool,
    // Forgotten on the standby, kept only until its receipt is delivered.
    #[serde(default, skip_serializing)]
    dismissed: bool,
}

pub(crate) fn host(name: &str) -> bool {
    crate::workload_balancer::linked::valid_host(name)
        && (tailnet_name(name) || (cfg!(test) && name.ends_with(".tailnet.example")))
}

pub(crate) fn identifier(s: &str) -> bool {
    t3_chat::valid(s) && !s.contains('%') && crate::harness_api::redact_text(s) == s
}

fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.starts_with('.')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && identifier(s)
}

/// Normalize HTTPS and scp-style Git origins, dropping neither credentials nor
/// query parameters silently. Reject the whole origin if either is present.
pub(crate) fn remote(raw: &str) -> Option<String> {
    let (domain, path) = if let Some(s) = raw.strip_prefix("git@") {
        s.split_once(':')?
    } else {
        raw.strip_prefix("https://")?.split_once('/')?
    };
    if !crate::workload_balancer::linked::valid_host(domain) {
        return None;
    }
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    (slug(owner) && slug(repo)).then(|| format!("https://{domain}/{owner}/{repo}"))
}

impl Checkpoint {
    pub(crate) fn sanitize(&mut self) -> Result<()> {
        self.title = peer_text(&self.title, TITLE_BYTES).ok_or(INVALID)?;
        self.handoff_summary = peer_text(&self.handoff_summary, SUMMARY_BYTES).ok_or(INVALID)?;
        if self.bookmark_sha256.is_some() != self.generation.is_some()
            || self.bookmark_sha256.as_ref().is_some_and(|sha| sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()))
            || !host(&self.source_node)
            || !host(&self.active_node)
            || !identifier(&self.source_thread_id)
            || self
                .resumed_thread_id
                .as_deref()
                .is_some_and(|id| !identifier(id))
            || self
                .tombstone_target_node
                .as_deref()
                .is_some_and(|n| !host(n))
            || remote(&self.repo_remote_url).as_ref() != Some(&self.repo_remote_url)
            || self.branch.len() > 160
            || !self.branch.split('/').all(slug)
            || !matches!(self.head_sha.len(), 40 | 64)
            || !self.head_sha.bytes().all(|b| b.is_ascii_hexdigit())
            || self.epoch == 0
            || self.updated_at_secs < 0
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn same(&self, node: &str, id: &str) -> bool {
        self.source_node == node && self.source_thread_id == id
    }

    fn next(&self) -> Result<u64> {
        self.epoch.checked_add(1).ok_or(STALE)
    }
}

impl Record {
    fn released(&self) -> bool {
        self.checkpoint.tombstone_target_node.is_some()
    }

    /// A completed takeover whose source may not have heard of it.
    fn undelivered(&self) -> bool {
        !self.originated_here && self.checkpoint.resumed_thread_id.is_some() && !self.receipt_acked
    }

    fn valid(&self) -> bool {
        let c = &self.checkpoint;
        let mut clean = c.clone();
        host(&self.standby)
            && self.standby != c.source_node
            && clean.sanitize().is_ok()
            && &clean == c
            && c.tombstone_target_node
                .as_ref()
                .is_none_or(|n| n == &self.standby)
            && (!self.profile_pending || (!self.originated_here && c.resumed_thread_id.is_some()))
            && (!self.stopping || !self.released())
            && (!self.snapshot_pending || (self.originated_here && self.stopping))
            && (!self.unacked || (self.originated_here && !self.released() && !self.stopping))
            && (!(self.receipt_acked || self.dismissed)
                || (!self.originated_here && c.resumed_thread_id.is_some()))
            && (if c.resumed_thread_id.is_some() {
                self.released() && c.active_node == self.standby && self.pending_project.is_none()
            } else {
                c.active_node == c.source_node
                    && self
                        .pending_project
                        .as_deref()
                        .is_none_or(|id| self.released() && identifier(id))
            })
    }
}

fn load(root: &Path) -> Result<Vec<Record>> {
    storage::verify_dir_no_reparse(root).map_err(|_| UNAVAILABLE)?;
    let path = root.join(FILE);
    let mut rows: Vec<Record> =
        if storage::regular_exists_no_follow(&path).map_err(|_| UNAVAILABLE)? {
            let bytes = storage::read(&path, MAX_BYTES).map_err(|_| UNAVAILABLE)?;
            serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?
        } else {
            Vec::new()
        };
    // Read second: the writer replaces it first.
    sidecar::overlay(root, &mut rows)?;
    validate(&rows)?;
    Ok(rows)
}

fn validate(rows: &[Record]) -> Result<()> {
    // Forgotten receipts live in the sidecar, outside this capacity.
    if rows.iter().filter(|r| !r.dismissed).count() > MAX_ROWS {
        return Err("t3_checkpoint_capacity");
    }
    for (i, row) in rows.iter().enumerate() {
        if !row.valid()
            || !row.dismissed
                && rows[..i].iter().any(|r| {
                    !r.dismissed
                        && r.checkpoint.source_thread_id == row.checkpoint.source_thread_id
                })
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

fn update<T>(root: &Path, f: impl FnOnce(&mut Vec<Record>) -> Result<T>) -> Result<T> {
    storage::verify_dir_no_reparse(root).map_err(|_| UNAVAILABLE)?;
    let _lock = storage::lock(&root.join(LOCK))
        .map_err(|_| UNAVAILABLE)?
        .ok_or("t3_busy")?;
    let mut rows = load(root)?;
    let result = f(&mut rows)?;
    save_rows(root, &mut rows)?;
    Ok(result)
}

fn save_rows(root: &Path, rows: &mut Vec<Record>) -> Result<()> {
    commit_rows(root, rows, |path, bytes| {
        storage::atomic_private(path, bytes).map_err(|_| UNAVAILABLE)
    })
}

/// `replace` installs the checkpoint file, the last write that must succeed.
fn commit_rows(
    root: &Path,
    rows: &mut Vec<Record>,
    replace: impl FnOnce(&Path, &[u8]) -> Result<()>,
) -> Result<()> {
    let cutoff = chrono::Utc::now().timestamp() - FINISHED_TTL_SECS;
    let expired = |r: &Record| {
        !r.profile_pending
            && !r.dismissed
            && !r.undelivered()
            && r.checkpoint.resumed_thread_id.is_some()
            && r.checkpoint.updated_at_secs < cutoff
    };
    // A source retires an epoch before it forgets the row that holds it.
    let retiring = rows.iter().filter(|r| r.originated_here && expired(r));
    if let Some(epoch) = retiring.map(|r| r.checkpoint.epoch).max() {
        watermark::retire(root, epoch)?;
    }
    // A standby remembers the epoch, so a late replay cannot recreate the mirror.
    // Without room for that mark the row itself stays as the memory.
    let mut unmarked = Vec::new();
    for r in rows.iter().filter(|r| !r.originated_here && expired(r)) {
        let c = &r.checkpoint;
        match watermark::record(root, &c.source_node, &c.source_thread_id, c.epoch) {
            Err("t3_cancel_capacity") => unmarked.push(c.source_thread_id.clone()),
            other => other?,
        }
    }
    rows.retain(|r| {
        !expired(r) || !r.originated_here && unmarked.contains(&r.checkpoint.source_thread_id)
    });
    validate(rows)?;
    let kept: Vec<&Record> = rows.iter().filter(|r| !r.dismissed).collect();
    let bytes = serde_json::to_vec(&kept).map_err(|_| UNAVAILABLE)?;
    if bytes.len() > MAX_BYTES {
        return Err("t3_checkpoint_capacity");
    }
    let held = sidecar::save(root, rows)?;
    replace(&root.join(FILE), &bytes)?;
    if held {
        // The change is committed. A leftover mark matches no row.
        let _ = sidecar::prune(root, rows);
    }
    Ok(())
}

// Before the launch result is durably recorded its thread ID is unknown.
// Fence restricted transfers until replay of the same request identifies it.
fn awaiting_profile(r: &Record, id: &str) -> bool {
    (!r.dismissed
        && r.pending_project.is_some()
        && t3_chat::transfer::excluded(&r.checkpoint))
        || (r.profile_pending && r.checkpoint.resumed_thread_id.as_deref() == Some(id))
}

pub(crate) fn profile_ready(root: &Path, id: &str) -> Result<bool> {
    load(root).map(|rows| !rows.iter().any(|r| awaiting_profile(r, id)))
}

pub(crate) fn send_allowed(root: &Path, id: &str) -> Result<bool> {
    load(root).map(|rows| {
        !rows.iter().any(|r| {
            (r.originated_here && r.checkpoint.source_thread_id == id && (r.stopping || r.released()))
                || awaiting_profile(r, id)
        })
    })
}

fn find<'a>(rows: &'a mut [Record], source: &str, id: &str, epoch: u64) -> Result<&'a mut Record> {
    rows.iter_mut()
        .find(|r| !r.dismissed && r.checkpoint.same(source, id) && r.checkpoint.epoch == epoch)
        .ok_or(STALE)
}

fn forget(root: &Path, local: &str, expected: &Record) -> Result<()> {
    update(root, |rows| {
        let i = rows.iter().position(|r| r == expected).ok_or(STALE)?;
        let r = &rows[i];
        let owner = if r.originated_here {
            &r.checkpoint.source_node
        } else {
            &r.standby
        };
        if owner != local
            || r.profile_pending
            || r.stopping
            || (r.checkpoint.resumed_thread_id.is_none() && (!r.originated_here || r.released()))
        {
            return Err("t3_forget_fenced");
        }
        let c = &r.checkpoint;
        if r.originated_here {
            watermark::retire(root, c.epoch)?;
        } else {
            // The source may replay its release until it has the receipt.
            watermark::record(root, &c.source_node, &c.source_thread_id, c.epoch)?;
        }
        if r.originated_here || r.receipt_acked {
            rows.remove(i);
        } else {
            rows[i].dismissed = true;
        }
        Ok(())
    })
}

// A cancel is a peer checkpoint message, never permission to invoke a local action.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cancel {
    source_thread_id: String,
    epoch: u64,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Message {
    Checkpoint(Box<Record>),
    Cancel { cancel: Cancel },
}

fn cancel_mirror(rows: &mut Vec<Record>, local: &str, sender: &str, cancel: Cancel) -> Result<()> {
    let Some(i) = rows
        .iter()
        .position(|r| !r.dismissed && r.checkpoint.same(sender, &cancel.source_thread_id))
    else {
        return Ok(());
    };
    let r = &rows[i];
    if r.originated_here
        || r.standby != local
        || r.stopping
        || r.released()
        || r.checkpoint.epoch > cancel.epoch
    {
        return Err(STALE);
    }
    rows.remove(i);
    Ok(())
}

/// Apply one authenticated peer message while the checkpoint lock is held.
fn apply(
    root: &Path,
    rows: &mut Vec<Record>,
    local: &str,
    sender: &str,
    message: Message,
) -> Result<()> {
    match message {
        Message::Checkpoint(record) => {
            let c = &record.checkpoint;
            // A forgotten receipt fences its release for as long as it is kept,
            // however many later cancellations evict the watermark.
            let forgotten = |r: &Record| {
                r.dismissed
                    && r.checkpoint.same(sender, &c.source_thread_id)
                    && c.epoch <= r.checkpoint.epoch
            };
            if c.source_node == sender
                && (rows.iter().any(forgotten)
                    || watermark::cancelled(root, sender, &c.source_thread_id, c.epoch)?)
            {
                return Err(STALE);
            }
            accept(rows, local, sender, *record)
        }
        Message::Cancel { cancel } => {
            // Recorded first: a cancel can arrive before the checkpoint it
            // cancels, and a crash here only repeats the delivery.
            watermark::record(root, sender, &cancel.source_thread_id, cancel.epoch)?;
            cancel_mirror(rows, local, sender, cancel)
        }
    }
}

/// Only the original sender may publish a mirror or release. Only the
/// designated recipient may return the matching next-epoch receipt.
fn accept(rows: &mut Vec<Record>, local: &str, sender: &str, mut incoming: Record) -> Result<()> {
    // Older peers carry the restriction only in the checkpoint text.
    incoming.checkpoint.ml_tainted |= t3_chat::transfer::excluded(&incoming.checkpoint);
    incoming.checkpoint.sanitize()?;
    incoming.unacked = false;
    incoming.receipt_acked = false;
    incoming.dismissed = false;
    if !incoming.valid() || incoming.profile_pending || incoming.stopping || incoming.pending_project.is_some() {
        return Err(INVALID);
    }
    let c = &incoming.checkpoint;
    // A forgotten receipt is only outbound: nothing received replaces it.
    if rows
        .iter()
        .any(|r| !r.dismissed && duplicate(r, &incoming, local, sender))
    {
        return Ok(());
    }
    // A receipt for a mirror this source no longer holds is complete. The row
    // may have been forgotten or expired, possibly before a floor was kept.
    if c.source_node == local
        && incoming.standby == sender
        && c.resumed_thread_id.is_some()
        && !rows
            .iter()
            .any(|r| !r.dismissed && r.checkpoint.same(local, &c.source_thread_id))
    {
        return Ok(());
    }
    let old = rows
        .iter_mut()
        .find(|r| !r.dismissed && r.checkpoint.source_thread_id == c.source_thread_id);
    if old.as_ref().is_some_and(|r| r.checkpoint.epoch >= c.epoch) {
        return Err(STALE);
    }
    if c.source_node == local && incoming.standby == sender && c.resumed_thread_id.is_some() {
        let r = old.ok_or(INVALID)?;
        if !r.originated_here
            || !r.released()
            || r.standby != sender
            || r.checkpoint.source_node != local
            || r.checkpoint.next()? != c.epoch
            || r.checkpoint.resumed_thread_id.is_some()
        {
            return Err(INVALID);
        }
        r.checkpoint.active_node = sender.to_owned();
        r.checkpoint
            .resumed_thread_id
            .clone_from(&c.resumed_thread_id);
        r.checkpoint.epoch = c.epoch;
        // Retention starts on receipt, independent of the standby clock.
        r.checkpoint.updated_at_secs = chrono::Utc::now().timestamp();
    } else if c.source_node == sender && incoming.standby == local && c.resumed_thread_id.is_none()
    {
        incoming.originated_here = false;
        incoming.checkpoint.auto_failover = false;
        if let Some(r) = old {
            if r.originated_here
                || r.released()
                || r.standby != local
                || r.checkpoint.source_node != sender
            {
                return Err(INVALID);
            }
            if r.checkpoint.repo_remote_url == incoming.checkpoint.repo_remote_url {
                incoming.checkpoint.auto_failover = r.checkpoint.auto_failover;
            }
            incoming.checkpoint.ml_tainted |= t3_chat::transfer::excluded(&r.checkpoint);
            *r = incoming;
        } else {
            rows.push(incoming);
        }
    } else {
        return Err(INVALID);
    }
    Ok(())
}

/// An authenticated replay of what is already stored: another daemon sharing the
/// state directory published first, or the reply was lost. Acknowledge it.
fn duplicate(stored: &Record, incoming: &Record, local: &str, sender: &str) -> bool {
    let (old, c) = (&stored.checkpoint, &incoming.checkpoint);
    if !old.same(&c.source_node, &c.source_thread_id)
        || old.epoch != c.epoch
        || stored.standby != incoming.standby
    {
        return false;
    }
    if c.source_node == local && incoming.standby == sender {
        stored.originated_here
            && c.resumed_thread_id.is_some()
            && old.resumed_thread_id == c.resumed_thread_id
            && old.active_node == c.active_node
    } else if c.source_node == sender && incoming.standby == local {
        // Auto-resume is the standby's own choice and restrictions only accumulate.
        let mut payload = c.clone();
        payload.auto_failover = old.auto_failover;
        payload.ml_tainted |= t3_chat::transfer::excluded(old);
        !stored.originated_here && c.resumed_thread_id.is_none() && *old == payload
    } else {
        false
    }
}

/// Hold the cross-process lock through launch. Pin the project before crossing
/// the MCP boundary so an ambiguous outcome can only retry the identical key.
fn resume(
    root: &Path,
    expected: &Record,
    project: &str,
    automatic: bool,
    launch: impl FnOnce(&Checkpoint, &str) -> Result<String>,
) -> Result<String> {
    let c = &expected.checkpoint;
    let epoch = c.next()?;
    let needs_profile = c.bookmark_sha256.is_some() || t3_chat::transfer::excluded(c);
    let key = format!("failover:{}:{epoch}", c.source_thread_id);
    update(root, |rows| {
        let r = find(rows, &c.source_node, &c.source_thread_id, c.epoch)?;
        if r.originated_here
            || r != expected
            || !r.released()
            || r.checkpoint.resumed_thread_id.is_some()
            || (automatic && !r.checkpoint.auto_failover)
            || r.pending_project.as_deref().is_some_and(|p| p != project)
        {
            return Err("t3_resume_fenced");
        }
        r.pending_project = Some(project.to_owned());
        // Persist under the same lock as launch. A refusal on a recovery
        // attempt cannot disprove submission of an earlier ambiguous call.
        save_rows(root, rows)?;
        let r = find(rows, &c.source_node, &c.source_thread_id, c.epoch)?;
        let id = match launch(c, &key) {
            Err(code @ ("t3_runtime_restricted" | "t3_unavailable"))
                if expected.pending_project.is_none() => {
                r.pending_project = None;
                return Ok(Err(code));
            }
            result => result?,
        };
        if !identifier(&id) { return Err("t3_launch_unconfirmed"); }
        r.checkpoint.epoch = epoch;
        r.checkpoint.active_node.clone_from(&r.standby);
        r.checkpoint.resumed_thread_id = Some(id.clone());
        r.checkpoint.updated_at_secs = chrono::Utc::now().timestamp();
        r.pending_project = None;
        r.profile_pending = needs_profile;
        Ok(Ok(id))
    })?.inspect(|_| {
        if needs_profile {
            // Opening the store also drains pending receipts after a restart.
            let _ = crate::threads::ThreadStore::open(root);
        }
    })
}

/// Retry locally even while the peer or T3 bridge is offline. Only clear a
/// pending bit after its profile write succeeds. Never enter the launch path.
pub(crate) fn reconcile_profiles(root: &Path, store: &crate::threads::ThreadStore) {
    if !load(root).is_ok_and(|rows| rows.iter().any(|r| r.profile_pending)) {
        return;
    }
    let _ = update(root, |rows| {
        for r in rows.iter_mut().filter(|r| r.profile_pending) {
            let c = &r.checkpoint;
            let id = c.resumed_thread_id.as_deref().ok_or(INVALID)?;
            let receipt = c.bookmark_sha256.as_deref().zip(c.generation);
            match store.reconcile_takeover(id, receipt, t3_chat::transfer::excluded(c)) {
                Ok(()) => {
                    // Retain the receipt from when it first becomes deliverable.
                    r.checkpoint.updated_at_secs = chrono::Utc::now().timestamp();
                    r.profile_pending = false;
                }
                Err(e) => eprintln!("warning: takeover profile reconciliation deferred: {e}"),
            }
        }
        Ok(())
    });
}
