//! Bounded LRU per-session deduplication for the prompt advisories.
//!
//! Persists across one-shot `fw-hook-shim` process invocations at
//! `<skill_dir>/daemon/lesson-inject-dedup.json` under a sidecar lock with atomic writes.
//! `polymath_research` keeps its pack IDs in a file of its own in the same format.

use super::{
    strict_limits, validate_id, verify_dir_no_reparse, DAEMON_DIR, EXPECTED_SCHEMA_VERSION,
    MAX_NODE_CHARS,
};
use crate::core_compat::json::{parse_strict, to_python_json_compact};
use crate::core_compat::storage::{
    abspath, atomic_write_bytes, lock_sidecar, read_bytes_bounded, ReadState,
};
use crate::turn_budget::{Budget, Source};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Maximum tracked sessions in the bounded session deduplication LRU.
pub const MAX_DEDUP_SESSIONS: usize = 256;
/// Maximum lesson IDs remembered per session in the bounded deduplication store.
const MAX_DEDUP_IDS_PER_SESSION: usize = 256;
/// Maximum on-disk byte size accepted for the durable session deduplication store (256 KiB).
pub(super) const MAX_DEDUP_FILE_BYTES: usize = 256 * 1024;
pub(super) const DEDUP_STORE_FILE: &str = "lesson-inject-dedup.json";
pub(super) const DEDUP_LOCK_FILE: &str = "lesson-inject-dedup.lock";

/// Bounded LRU tracking lesson IDs already injected per session (zero duplicates across turns
/// and across one-shot `fw-hook-shim` process invocations).
#[derive(Debug, Default)]
pub struct SessionDedup {
    injected: BTreeMap<String, BTreeSet<String>>,
    order: VecDeque<String>,
}

impl SessionDedup {
    pub const fn new() -> Self {
        Self {
            injected: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn already_injected(&self, session_id: &str, lesson_id: &str) -> bool {
        self.injected
            .get(session_id)
            .is_some_and(|seen| seen.contains(lesson_id))
    }

    pub fn seen_set(&self, session_id: &str) -> Option<&BTreeSet<String>> {
        self.injected.get(session_id)
    }

    pub fn record(&mut self, session_id: &str, lesson_ids: impl IntoIterator<Item = String>) {
        if session_id.trim().is_empty() {
            return;
        }
        let mut seen = self.injected.remove(session_id).unwrap_or_default();
        self.order.retain(|s| s != session_id);
        for id in lesson_ids {
            if seen.len() >= MAX_DEDUP_IDS_PER_SESSION {
                break;
            }
            seen.insert(id);
        }
        self.injected.insert(session_id.to_owned(), seen);
        self.order.push_back(session_id.to_owned());
        while self.injected.len() > MAX_DEDUP_SESSIONS {
            if let Some(oldest) = self.order.pop_front() {
                self.injected.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn clear_session(&mut self, session_id: &str) {
        self.injected.remove(session_id);
        self.order.retain(|s| s != session_id);
    }

    pub(super) fn from_json(doc: &Value) -> Option<Self> {
        let obj = doc.as_object()?;
        if obj.get("schema_version")?.as_u64()? != EXPECTED_SCHEMA_VERSION {
            return None;
        }
        let sessions = obj.get("sessions")?.as_array()?;
        let mut out = Self::new();
        for entry in sessions.iter().take(MAX_DEDUP_SESSIONS) {
            let e = entry.as_object()?;
            let sid = e.get("session_id")?.as_str()?.trim();
            if sid.is_empty() || sid.len() > MAX_NODE_CHARS {
                continue;
            }
            let ids: Vec<String> = e
                .get("lesson_ids")?
                .as_array()?
                .iter()
                .filter_map(|v| v.as_str().and_then(validate_id))
                .take(MAX_DEDUP_IDS_PER_SESSION)
                .collect();
            out.record(sid, ids);
        }
        Some(out)
    }

    fn to_json_bytes(&self) -> Vec<u8> {
        let sessions: Vec<Value> = self
            .order
            .iter()
            .filter_map(|sid| {
                let ids = self.injected.get(sid)?;
                Some(json!({
                    "session_id": sid,
                    "lesson_ids": ids.iter().collect::<Vec<_>>(),
                }))
            })
            .collect();
        to_python_json_compact(&json!({
            "schema_version": EXPECTED_SCHEMA_VERSION,
            "sessions": sessions,
        }))
        .into_bytes()
    }

    /// Serialize dedup state within `max_bytes`, evicting oldest sessions first so the latest
    /// session's recorded IDs are never silently dropped on disk.
    pub(super) fn serialize_bounded_json_bytes(&mut self, max_bytes: usize) -> Vec<u8> {
        loop {
            let bytes = self.to_json_bytes();
            if bytes.len() <= max_bytes || self.order.len() <= 1 {
                return bytes;
            }
            if let Some(oldest) = self.order.pop_front() {
                self.injected.remove(&oldest);
            } else {
                return bytes;
            }
        }
    }
}

fn durable_dedup_paths(
    skill_dir: &Path,
    (store, lock): (&str, &str),
) -> Option<(PathBuf, PathBuf, PathBuf)> {
    if skill_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let root = abspath(skill_dir);
    if !verify_dir_no_reparse(&root) {
        return None;
    }
    let daemon = root.join(DAEMON_DIR);
    if daemon.exists() && !verify_dir_no_reparse(&daemon) {
        return None;
    }
    let _ = std::fs::create_dir_all(&daemon);
    if !verify_dir_no_reparse(&daemon) {
        return None;
    }
    Some((root, daemon.join(store), daemon.join(lock)))
}

fn load_durable_dedup(root: &Path, store_path: &Path) -> SessionDedup {
    let (raw, state) = read_bytes_bounded(store_path, Some(root), MAX_DEDUP_FILE_BYTES);
    if state != ReadState::Ok {
        return SessionDedup::new();
    }
    raw.and_then(|bytes| parse_strict(&bytes, strict_limits(MAX_DEDUP_FILE_BYTES)).ok())
        .and_then(|doc| SessionDedup::from_json(&doc))
        .unwrap_or_default()
}

fn save_durable_dedup(store_path: &Path, dedup: &mut SessionDedup) {
    let bytes = dedup.serialize_bounded_json_bytes(MAX_DEDUP_FILE_BYTES);
    if bytes.len() <= MAX_DEDUP_FILE_BYTES {
        let _ = atomic_write_bytes(store_path, &bytes, true, 4, 15);
    }
}

pub(crate) fn reset(skill: &Path, sid: &str) {
    for files in [
        (DEDUP_STORE_FILE, DEDUP_LOCK_FILE),
        crate::polymath_research::DEDUP_FILES,
    ] {
        if !skill.join(DAEMON_DIR).join(files.0).is_file() {
            continue;
        }
        let Some((root, store, lock)) = durable_dedup_paths(skill, files) else {
            continue;
        };
        if let Ok(_lock) = lock_sidecar(&lock, Duration::from_millis(100), Duration::from_millis(5))
        {
            let mut state = load_durable_dedup(&root, &store);
            if state.seen_set(sid).is_some() {
                state.clear_session(sid);
                save_durable_dedup(&store, &mut state);
            }
        }
    }
}

/// Stage changes in memory under the module lock. Only commit IDs represented
/// in the final, successfully flushed reply. No prompt text is saved.
pub(crate) fn deliver(
    skill: &Path,
    source: Source,
    event: &mut Value,
    wire: crate::event::Wire,
    mut stdout: impl Write,
    evaluate: impl FnOnce(&Value, &mut SessionDedup, usize) -> Option<Value>,
) -> Option<()> {
    let files = if source == Source::Lesson {
        (DEDUP_STORE_FILE, DEDUP_LOCK_FILE)
    } else {
        crate::polymath_research::DEDUP_FILES
    };
    let sid = crate::turn_budget::session(event);
    let durable = if sid.is_some() {
        let (root, store, lock) = durable_dedup_paths(skill, files)?;
        let guard =
            lock_sidecar(&lock, Duration::from_millis(100), Duration::from_millis(5)).ok()?;
        Some((root, store, guard))
    } else {
        None
    };
    let mut state = durable
        .as_ref()
        .map(|(root, store, _)| load_durable_dedup(root, store))
        .unwrap_or_default();
    let budget = Budget::open(skill, event, source)?;
    if budget.duplicate(event) {
        let _ = stdout.write_all(b"{}\n");
        return None;
    }
    if budget.limit() < super::MIN_OUTPUT_BYTES {
        return None;
    }
    event["session_id"] = json!(sid);
    let envelope = evaluate(event, &mut state, budget.limit())?;
    let line = format!("{}\n", to_python_json_compact(&wire.reply(envelope)));
    if budget.write(stdout, &line) {
        if let Some((_, store, _guard)) = durable {
            save_durable_dedup(&store, &mut state);
        }
    }
    Some(())
}
