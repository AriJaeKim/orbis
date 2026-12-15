use super::parse::{parse_lesson_array, parse_lesson_object};
use super::snapshot::{configured_snapshot_path, sqlite_store_exists_in_dir};
use super::validation::sanitize_single_line;
use super::*;
use crate::http::SCHEMA_VERSION;
use crate::storage::{
    atomic, invalid, lock, read, regular_exists_no_follow, verify_dir_no_reparse,
    verify_parent_no_reparse,
};
use fw_core::json::{Limits, parse_strict};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct StoredLessonRecord {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) claim: String,
    pub(super) category: String,
    pub(super) tier: String,
    pub(super) state: String,
    pub(super) nodes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) proposer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) verifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) op: Option<String>,
    #[serde(flatten)]
    pub(super) extra: Map<String, Value>,
}

pub(super) struct StoredLessonStore {
    top_level: Map<String, Value>,
    pub(super) records: Vec<StoredLessonRecord>,
    pub(super) pending_l2_ids: HashSet<String>,
    pub(super) seq: u64,
    pub(super) audit_log: Vec<Value>,
}

impl StoredLessonRecord {
    pub(super) fn to_view(&self) -> CoachLessonView {
        CoachLessonView {
            id: self.id.clone(),
            title: self.title.clone(),
            claim: self.claim.clone(),
            category: self.category.clone(),
            tier: self.tier.clone(),
            state: self.state.clone(),
            nodes: self.nodes.clone(),
            note: self.note.clone(),
        }
    }
}

pub(super) fn resolve_write_store_path(
    rw: Option<(&Path, &Path)>,
    fw_dir: Option<&Path>,
    explicit_path: Option<&Path>,
) -> Result<PathBuf, CoachWriteError> {
    if let Some(path) = explicit_path {
        ensure_writable_json_path(path)?;
        return Ok(path.to_path_buf());
    }
    let Some((daemon_dir, skill_dir)) = rw else {
        if let Some(fw) = fw_dir
            && sqlite_store_exists_in_dir(fw).map_err(|_| CoachWriteError::Unavailable)?
        {
            return Err(CoachWriteError::UnsupportedStoreFormat);
        }
        return Err(CoachWriteError::Unavailable);
    };
    verify_dir_no_reparse(skill_dir).map_err(|_| CoachWriteError::Unavailable)?;
    if let Some(configured) =
        configured_snapshot_path(skill_dir).map_err(|_| CoachWriteError::Unavailable)?
    {
        ensure_writable_json_path(&configured)?;
        return Ok(configured);
    }
    verify_dir_no_reparse(daemon_dir).map_err(|_| CoachWriteError::Unavailable)?;
    for dir in [daemon_dir, skill_dir] {
        for name in DEFAULT_SNAPSHOT_FILES {
            let candidate = dir.join(name);
            if regular_exists_no_follow(&candidate).map_err(|_| CoachWriteError::Unavailable)? {
                ensure_writable_json_path(&candidate)?;
                return Ok(candidate);
            }
        }
    }
    for dir in [skill_dir, daemon_dir] {
        if sqlite_store_exists_in_dir(dir).map_err(|_| CoachWriteError::Unavailable)? {
            return Err(CoachWriteError::UnsupportedStoreFormat);
        }
    }
    if let Some(fw) = fw_dir
        && fw != skill_dir
        && fw != daemon_dir
        && sqlite_store_exists_in_dir(fw).map_err(|_| CoachWriteError::Unavailable)?
    {
        return Err(CoachWriteError::UnsupportedStoreFormat);
    }
    let default_path = daemon_dir.join(DEFAULT_WRITE_STORE_FILE);
    ensure_writable_json_path(&default_path)?;
    Ok(default_path)
}

pub(super) fn is_sqlite_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sqlite3"))
}

fn ensure_writable_json_path(path: &Path) -> Result<(), CoachWriteError> {
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
        || is_sqlite_path(path)
    {
        return Err(CoachWriteError::UnsupportedStoreFormat);
    }
    verify_parent_no_reparse(path).map_err(|_| CoachWriteError::Unavailable)?;
    let _ = regular_exists_no_follow(path).map_err(|_| CoachWriteError::Unavailable)?;
    Ok(())
}

pub(super) fn acquire_store_lock(
    lock_path: &Path,
    wait: Duration,
    poll: Duration,
) -> Result<crate::storage::FileLock, CoachWriteError> {
    let deadline = Instant::now() + wait;
    loop {
        match lock(lock_path) {
            Ok(Some(guard)) => return Ok(guard),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(CoachWriteError::Unavailable);
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(poll.min(remaining));
            }
            Err(_) => return Err(CoachWriteError::Unavailable),
        }
    }
}

pub(super) fn mutate_json_store<T>(
    path: &Path,
    mutate: impl FnOnce(&mut StoredLessonStore) -> Result<T, CoachWriteError>,
) -> Result<T, CoachWriteError> {
    ensure_writable_json_path(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(CoachWriteError::Unavailable)?;
    let lock_path = parent.join(STORE_LOCK_FILE);
    let _guard = acquire_store_lock(
        &lock_path,
        Duration::from_millis(COACH_LOCK_WAIT_MS),
        Duration::from_millis(COACH_LOCK_POLL_MS),
    )?;

    // Fail closed if creating default `coach-lessons.json` would shadow an active
    // sibling `.jsonl` or sibling/nested `.sqlite3` store.
    if path.file_name() == Some(OsStr::new(DEFAULT_WRITE_STORE_FILE))
        && !regular_exists_no_follow(path).map_err(|_| CoachWriteError::Unavailable)?
        && (regular_exists_no_follow(&parent.join(DEFAULT_JSONL_STORE_FILE))
            .map_err(|_| CoachWriteError::Unavailable)?
            || sqlite_store_exists_in_dir(parent).map_err(|_| CoachWriteError::Unavailable)?)
    {
        return Err(CoachWriteError::UnsupportedStoreFormat);
    }

    let mut store = load_stored_store(path).map_err(|_| CoachWriteError::Unavailable)?;
    let result = mutate(&mut store)?;

    let mut out_map = store.top_level;
    out_map.insert("schema_version".to_owned(), Value::from(SCHEMA_VERSION));
    out_map.insert("available".to_owned(), Value::Bool(true));
    out_map.insert("seq".to_owned(), Value::from(store.seq));
    out_map.insert(
        "lessons".to_owned(),
        serde_json::to_value(&store.records).map_err(|_| CoachWriteError::Unavailable)?,
    );
    if !store.audit_log.is_empty() {
        out_map.insert("audit_log".to_owned(), Value::Array(store.audit_log));
    }
    let payload = Value::Object(out_map);
    let bytes = serde_json::to_vec_pretty(&payload).map_err(|_| CoachWriteError::Unavailable)?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err(CoachWriteError::StoreLimitReached);
    }
    // Re-verify target has not been swapped for a reparse point / symlink under lock.
    let _ = regular_exists_no_follow(path).map_err(|_| CoachWriteError::Unavailable)?;
    atomic(path, &bytes, None).map_err(|_| CoachWriteError::Unavailable)?;
    Ok(result)
}

const KNOWN_RECORD_KEYS: [&str; 11] = [
    "id", "title", "claim", "category", "tier", "state", "nodes", "note", "proposer", "verifier",
    "op",
];

fn load_stored_store(path: &Path) -> io::Result<StoredLessonStore> {
    verify_parent_no_reparse(path)?;
    if !regular_exists_no_follow(path)? {
        return Ok(StoredLessonStore {
            top_level: Map::new(),
            records: Vec::new(),
            pending_l2_ids: HashSet::new(),
            seq: 0,
            audit_log: Vec::new(),
        });
    }
    let bytes = read(path, MAX_STORE_BYTES)?;
    let limits = Limits {
        max_bytes: MAX_STORE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits).map_err(|_| invalid("corrupt coach lessons JSON"))?;
    let (top_level, items, pending_l2_ids, seq, audit_log) = match value {
        Value::Array(arr) => (Map::new(), arr, HashSet::new(), 0, Vec::new()),
        Value::Object(mut map) => {
            if let Some(version) = map.get("schema_version")
                && version.as_u64() != Some(u64::from(SCHEMA_VERSION))
            {
                return Err(invalid("unsupported coach lessons schema_version"));
            }
            if map.contains_key("events") {
                return Err(invalid("cannot mutate read-only events snapshot"));
            }
            let seq = match map.remove("seq") {
                None | Some(Value::Null) => 0,
                Some(v) => v
                    .as_u64()
                    .ok_or_else(|| invalid("coach lessons seq must be a non-negative integer"))?,
            };
            let audit_log = match map.remove("audit_log") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(arr)) => arr,
                Some(_) => return Err(invalid("coach lessons audit_log must be a JSON array")),
            };
            let mut pending_ids = HashSet::new();
            if let Some(pending_val) = map.get("pending_l2") {
                let pending_arr = pending_val
                    .as_array()
                    .ok_or_else(|| invalid("pending_l2 must be a JSON array"))?;
                for pending in parse_lesson_array(pending_arr, Some("l2_pending"))? {
                    pending_ids.insert(pending.id);
                }
            }
            if let Some(avail) = map.get("available") {
                let Some(flag) = avail.as_bool() else {
                    return Err(invalid("coach lessons available must be a boolean"));
                };
                if !flag {
                    if let Some(lessons) = map.get("lessons")
                        && !lessons.as_array().is_some_and(Vec::is_empty)
                    {
                        return Err(invalid("unavailable snapshot must not carry lessons"));
                    }
                    if !pending_ids.is_empty() {
                        return Err(invalid("unavailable snapshot must not carry pending_l2"));
                    }
                    map.remove("lessons");
                    return Ok(StoredLessonStore {
                        top_level: map,
                        records: Vec::new(),
                        pending_l2_ids: pending_ids,
                        seq,
                        audit_log,
                    });
                }
            }
            let lessons_val = map
                .remove("lessons")
                .ok_or_else(|| invalid("coach lessons object must contain a lessons array"))?;
            let Value::Array(arr) = lessons_val else {
                return Err(invalid("coach lessons object must contain a lessons array"));
            };
            (map, arr, pending_ids, seq, audit_log)
        }
        _ => return Err(invalid("coach lessons JSON must be an object or array")),
    };
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in &items {
        let view = parse_lesson_object(item, None)?;
        if !seen.insert(view.id.clone()) {
            return Err(invalid("duplicate lesson id in snapshot"));
        }
        let obj = item
            .as_object()
            .ok_or_else(|| invalid("lesson entry must be object"))?;
        let proposer = match obj.get("proposer") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let cleaned = sanitize_single_line(s, MAX_ACTOR_CHARS);
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            Some(_) => return Err(invalid("lesson proposer must be a string")),
        };
        let verifier = match obj.get("verifier") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let cleaned = sanitize_single_line(s, MAX_ACTOR_CHARS);
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            Some(_) => return Err(invalid("lesson verifier must be a string")),
        };
        let op = match obj.get("op") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let cleaned = sanitize_single_line(s, MAX_OP_CHARS);
                if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                }
            }
            Some(_) => return Err(invalid("lesson op must be a string")),
        };
        let mut extra = Map::new();
        for (k, v) in obj {
            if !KNOWN_RECORD_KEYS.contains(&k.as_str()) {
                extra.insert(k.clone(), v.clone());
            }
        }
        out.push(StoredLessonRecord {
            id: view.id,
            title: view.title,
            claim: view.claim,
            category: view.category,
            tier: view.tier,
            state: view.state,
            nodes: view.nodes,
            note: view.note,
            proposer,
            verifier,
            op,
            extra,
        });
    }
    Ok(StoredLessonStore {
        top_level,
        records: out,
        pending_l2_ids,
        seq,
        audit_log,
    })
}
