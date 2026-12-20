//! Durable snapshot of the mid-turn steer queue at `<state_dir>/steer_queue.json`.
//!
//! Lock order: the in-memory queue mutex, then this sidecar lock. No SQLite
//! transaction is ever held here. A corrupt or redirected file disables
//! persistence for the daemon lifetime and is never overwritten.
#![forbid(unsafe_code)]

use super::{
    MAX_QUEUED_STEERS, MAX_STEER_MESSAGE_BYTES, MAX_STEER_QUEUES, PromptSteerItem,
    is_valid_thread_output_id,
};
use crate::storage::{
    atomic, ensure_dir_no_reparse, read, regular_exists_no_follow,
};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

pub const STEER_QUEUE_FILE_NAME: &str = "steer_queue.json";
const STEER_QUEUE_SCHEMA_VERSION: u8 = 1;
// JSON escaping can grow each message byte to six bytes; 1 KiB covers per-item fields.
const STEER_ITEM_OVERHEAD_BYTES: usize = 1024;
const MAX_STEER_QUEUE_FILE_BYTES: usize =
    MAX_STEER_QUEUES * MAX_QUEUED_STEERS * (MAX_STEER_MESSAGE_BYTES * 6 + STEER_ITEM_OVERHEAD_BYTES);
const MAX_STEER_ID_LEN: usize = 128;

/// One target's persisted steers. `pending` were never handed out (or were
/// reserved by a turn that did not start); `delivered` await an exact ack.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SteerTargetSnapshot {
    pub(super) target_id: String,
    #[serde(default)]
    pub(super) pending: Vec<PromptSteerItem>,
    #[serde(default)]
    pub(super) delivered: Vec<PromptSteerItem>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SteerQueueFile<T> {
    schema_version: u8,
    targets: T,
}

/// Owner of `steer_queue.json` and its sidecar lock.
#[derive(Debug)]
pub(super) struct SteerJournal {
    state_dir: PathBuf,
    disabled: AtomicBool,
}

impl SteerJournal {
    pub(super) fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            disabled: AtomicBool::new(false),
        }
    }

    fn path(&self) -> PathBuf {
        self.state_dir.join(STEER_QUEUE_FILE_NAME)
    }

    fn disable(&self, why: &str) -> String {
        self.disabled.store(true, Ordering::SeqCst);
        format!("steer queue store disabled: {why}")
    }

    /// Read the snapshot. A missing file is empty; anything invalid disables writes.
    pub(super) fn load(&self) -> Result<Vec<SteerTargetSnapshot>, String> {
        let path = self.path();
        if let Err(err) = ensure_dir_no_reparse(&self.state_dir) {
            return Err(self.disable(&err.to_string()));
        }
        match regular_exists_no_follow(&path) {
            Ok(false) => return Ok(Vec::new()),
            Ok(true) => {}
            Err(err) => return Err(self.disable(&err.to_string())),
        }
        let limits = Limits {
            max_bytes: MAX_STEER_QUEUE_FILE_BYTES,
            ..Limits::default()
        };
        let parsed = read(&path, MAX_STEER_QUEUE_FILE_BYTES)
            .map_err(|err| err.to_string())
            .and_then(|bytes| parse_strict(&bytes, limits).map_err(|err| err.to_string()))
            .and_then(|value| {
                serde_json::from_value::<SteerQueueFile<Vec<SteerTargetSnapshot>>>(value)
                    .map_err(|err| err.to_string())
            });
        match parsed {
            Ok(mut file) if file.schema_version == STEER_QUEUE_SCHEMA_VERSION && valid(&file.targets) => {
                let committed = self.load_committed()?;
                if !committed.is_empty() {
                    for target in &mut file.targets {
                        target.pending.retain(|item| !committed.contains(&item.id));
                    }
                    file.targets
                        .retain(|target| !target.pending.is_empty() || !target.delivered.is_empty());
                }
                Ok(file.targets)
            }
            Ok(_) => Err(self.disable("invalid snapshot")),
            Err(err) => Err(self.disable(&err)),
        }
    }

    fn committed_marker_path(&self, id: &str) -> PathBuf {
        let key = blake3::hash(id.as_bytes()).to_hex();
        self.state_dir.join(format!("steer-committed-{key}.done"))
    }

    /// Persist accepted steer IDs as lock-free per-item markers when a
    /// post-acceptance save fails, so neither `steer_queue.lock` nor a shared
    /// tombstone lock can block recording and a crash never replays them.
    pub(super) fn record_committed(&self, ids: &[String]) {
        if ids.is_empty() || self.disabled.load(Ordering::SeqCst) {
            return;
        }
        if let Err(err) = ensure_dir_no_reparse(&self.state_dir) {
            eprintln!("[web-host] {}", self.disable(&format!("steer committed marker failed: {err}")));
            return;
        }
        for id in ids {
            let path = self.committed_marker_path(id);
            if let Err(err) = atomic(&path, id.as_bytes(), None) {
                eprintln!("[web-host] {}", self.disable(&format!("steer committed marker failed: {err}")));
                return;
            }
        }
    }

    pub(super) fn load_committed(&self) -> Result<HashSet<String>, String> {
        let entries = std::fs::read_dir(&self.state_dir)
            .map_err(|err| self.disable(&err.to_string()))?;
        let mut committed = HashSet::new();
        for entry in entries {
            let entry = entry.map_err(|err| self.disable(&err.to_string()))?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.starts_with("steer-committed-") || !name_str.ends_with(".done") {
                continue;
            }
            let path = entry.path();
            match regular_exists_no_follow(&path) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(err) => return Err(self.disable(&err.to_string())),
            }
            let bytes = read(&path, MAX_STEER_ID_LEN)
                .map_err(|err| self.disable(&err.to_string()))?;
            let id = String::from_utf8(bytes)
                .map_err(|err| self.disable(&err.to_string()))?;
            let expected = format!("steer-committed-{}.done", blake3::hash(id.as_bytes()).to_hex());
            if id.is_empty() || expected != name_str {
                return Err(self.disable("corrupt steer committed marker"));
            }
            committed.insert(id);
        }
        Ok(committed)
    }

    fn clear_committed(&self, remaining_pending: &HashSet<&str>) {
        let Ok(entries) = std::fs::read_dir(&self.state_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.starts_with("steer-committed-") || !name_str.ends_with(".done") {
                continue;
            }
            let path = entry.path();
            let Ok(true) = regular_exists_no_follow(&path) else {
                continue;
            };
            let Ok(bytes) = read(&path, MAX_STEER_ID_LEN) else {
                continue;
            };
            let Ok(id) = String::from_utf8(bytes) else {
                continue;
            };
            if !remaining_pending.contains(id.as_str()) {
                let _ = crate::storage::remove_if_present(&path);
            }
        }
    }

    /// Keep this guard across reload, edit and replacement, in that order.
    pub(super) fn begin(&self) -> Result<fw_core::storage::SidecarLock, String> {
        if self.disabled.load(Ordering::SeqCst) {
            return Err("steer queue store disabled".to_owned());
        }
        ensure_dir_no_reparse(&self.state_dir).map_err(|err| err.to_string())?;
        crate::storage::store_lock(&self.path().with_extension("lock"))
            .map_err(|err| err.to_string())
    }

    /// A provider handoff can outlast the queue transaction. A separate OS
    /// lock pins just this target, and is released automatically after a crash.
    /// Never use the user-provided target itself as a filename.
    pub(super) fn reservation_path(&self, target: &str) -> PathBuf {
        let key = blake3::hash(target.as_bytes()).to_hex();
        self.state_dir.join(format!("steer-reservation-{key}.lock"))
    }

    pub(super) fn stamp(&self) -> Option<crate::storage::FileStamp> {
        crate::storage::file_stamp(&self.path())
    }

    pub(super) fn has_snapshot(&self) -> bool {
        !matches!(regular_exists_no_follow(&self.path()), Ok(false))
    }

    pub(super) fn save(
        &self,
        _guard: &fw_core::storage::SidecarLock,
        targets: &[SteerTargetSnapshot],
    ) -> Result<(), String> {
        if self.disabled.load(Ordering::SeqCst) || !valid(targets) {
            return Err("invalid or disabled steer queue".to_owned());
        }
        let path = self.path();
        regular_exists_no_follow(&path).map_err(|err| err.to_string())?;
        let bytes = serde_json::to_vec(&SteerQueueFile {
            schema_version: STEER_QUEUE_SCHEMA_VERSION,
            targets,
        })
        .map_err(|err| err.to_string())?;
        if bytes.len() > MAX_STEER_QUEUE_FILE_BYTES {
            return Err("steer queue snapshot too large".to_owned());
        }
        atomic(&path, &bytes, None).map_err(|err| err.to_string())?;
        let remaining_pending: HashSet<&str> = targets
            .iter()
            .flat_map(|t| t.pending.iter().map(|i| i.id.as_str()))
            .collect();
        self.clear_committed(&remaining_pending);
        Ok(())
    }
}

fn valid(targets: &[SteerTargetSnapshot]) -> bool {
    let mut ids = HashSet::new();
    let mut seen_targets = HashSet::new();
    targets.len() <= MAX_STEER_QUEUES
        && targets.iter().all(|target| {
            seen_targets.insert(target.target_id.as_str())
                && is_valid_thread_output_id(&target.target_id)
                && target.pending.len() + target.delivered.len() <= MAX_QUEUED_STEERS
                && target.pending.iter().chain(&target.delivered).all(|item| {
                    item.target_id == target.target_id
                        && !item.id.is_empty()
                        && item.id.len() <= MAX_STEER_ID_LEN
                        && item.request_id.as_deref().is_none_or(|id| super::validate_id(id).is_ok())
                        && !item.message.trim().is_empty()
                        && item.message.len() <= MAX_STEER_MESSAGE_BYTES
                        && ids.insert(item.id.clone())
                })
        })
}

#[cfg(test)]
#[path = "steer_journal_tests.rs"]
mod tests;
