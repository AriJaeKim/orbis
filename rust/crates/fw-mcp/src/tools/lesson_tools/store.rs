//! Lesson data model, store locking, and atomic persistence.

mod replay;

use self::replay::{apply_event, parse_store_bytes};
use super::config::CoachConfig;
use super::{LESSON_ID_DIGITS, MAX_STORE_BYTES, STORE_SCHEMA_VERSION};
use crate::sources::{is_safe_path, is_windows_device_path, read_bytes, SourceState};
use crate::strict_json::redact_secrets;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{fs, thread};

const RUBRIC_PROPOSAL_TAG: &str = "coach-proposal";

const TEMP_FILE_MAX_ATTEMPTS: u32 = 16;
const STORE_LOCK_TIMEOUT_MS: u64 = 5_000;
const STORE_LOCK_POLL_MS: u64 = 10;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EvidenceItem {
    pub(super) kind: String,
    pub(super) reference: String,
}

impl EvidenceItem {
    pub(super) fn to_json(&self) -> Value {
        json!({ "kind": self.kind, "ref": self.reference })
    }
}

#[derive(Debug, Clone)]
pub(super) struct StoreEvent {
    pub(super) id: i64,
    lesson_id: String,
    seq: u64,
    kind: String,
    actor: String,
    payload: Map<String, Value>,
    created_at: f64,
}

impl StoreEvent {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "lesson_id": self.lesson_id,
            "seq": self.seq,
            "kind": self.kind,
            "actor": self.actor,
            "payload": Value::Object(self.payload.clone()),
            "created_at": self.created_at
        })
    }
}

#[derive(Debug, Clone)]
pub(super) struct Lesson {
    pub(super) id: String,
    pub(super) state: String,
    pub(super) proposer: String,
    pub(super) proposer_pinned: bool,
    pub(super) provider: Option<String>,
    pub(super) claim: String,
    pub(super) key: String,
    pub(super) category: String,
    pub(super) op: String,
    pub(super) node_ids: Vec<String>,
    pub(super) evidence: Vec<EvidenceItem>,
    pub(super) supersedes: Option<String>,
    superseded_by: Option<String>,
    pub(super) contradicts: Vec<String>,
    pub(super) relates_to: Vec<String>,
    verifier: Option<String>,
    pub(super) verdict: Option<Value>,
    level: Option<String>,
    reasons: Vec<String>,
    note: Option<String>,
    pub(super) hits: u64,
    pub(super) events: u64,
    created_at: f64,
    entered_at: f64,
    review_at: f64,
    pub(super) origin: Option<String>,
}

impl Lesson {
    pub(super) fn to_view(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("id".into(), json!(self.id));
        map.insert("state".into(), json!(self.state));
        map.insert("proposer".into(), json!(self.proposer));
        map.insert("proposer_pinned".into(), json!(self.proposer_pinned));
        map.insert("provider".into(), json!(self.provider));
        map.insert("claim".into(), json!(redact_secrets(&self.claim)));
        map.insert("category".into(), json!(self.category));
        map.insert("op".into(), json!(self.op));
        map.insert("node_ids".into(), json!(self.node_ids));
        map.insert(
            "evidence".into(),
            Value::Array(
                self.evidence
                    .iter()
                    .map(|e| {
                        json!({
                            "kind": e.kind,
                            "ref": redact_secrets(&e.reference)
                        })
                    })
                    .collect(),
            ),
        );
        map.insert("verifier".into(), json!(self.verifier));
        map.insert("level".into(), json!(self.level));
        map.insert("reasons".into(), json!(self.reasons));
        if let Some(note) = &self.note {
            map.insert("note".into(), json!(redact_secrets(note)));
        } else {
            map.insert("note".into(), Value::Null);
        }
        if let Some(sup) = &self.supersedes {
            map.insert("supersedes".into(), json!(sup));
        }
        if let Some(by) = &self.superseded_by {
            map.insert("superseded_by".into(), json!(by));
        }
        if !self.contradicts.is_empty() || !self.relates_to.is_empty() {
            let mut links = Map::new();
            if !self.contradicts.is_empty() {
                links.insert("contradicts".into(), json!(self.contradicts));
            }
            if !self.relates_to.is_empty() {
                links.insert("relates_to".into(), json!(self.relates_to));
            }
            map.insert("links".into(), Value::Object(links));
        }
        map.insert("hits".into(), json!(self.hits));
        map.insert("events".into(), json!(self.events));
        map.insert("created_at".into(), json!(self.created_at));
        map.insert("entered_at".into(), json!(self.entered_at));
        map.insert("review_at".into(), json!(self.review_at));
        map
    }
}

#[derive(Debug, Clone)]
pub(super) struct LessonStore {
    pub(super) generation: String,
    persisted_events: usize,
    pub(super) events: Vec<StoreEvent>,
    pub(super) lessons: BTreeMap<String, Lesson>,
    pub(super) rubric_holds: HashSet<(String, u64)>,
}

impl LessonStore {
    fn empty(seed: &str) -> Self {
        Self {
            generation: sha256_hex(seed.as_bytes()),
            persisted_events: 0,
            events: Vec::new(),
            lessons: BTreeMap::new(),
            rubric_holds: HashSet::new(),
        }
    }

    fn next_event_id(&self) -> i64 {
        self.events.last().map_or(1, |e| e.id + 1)
    }

    pub(super) fn next_lesson_id(&self) -> String {
        format!(
            "L{:0width$}",
            self.lessons.len() + 1,
            width = LESSON_ID_DIGITS
        )
    }

    pub(super) fn head_digest(&self) -> String {
        let mut hasher = Sha256::new();
        for ev in &self.events {
            hasher.update(ev.id.to_string().as_bytes());
            hasher.update(b":");
            hasher.update(ev.lesson_id.as_bytes());
            hasher.update(b":");
            hasher.update(ev.seq.to_string().as_bytes());
            hasher.update(b":");
            hasher.update(ev.kind.as_bytes());
            hasher.update(b"\n");
        }
        hex::encode(hasher.finalize())
    }

    pub(super) fn append(
        &mut self,
        lesson_id: &str,
        kind: &str,
        actor: &str,
        payload: Map<String, Value>,
        now: f64,
    ) -> Result<(), String> {
        let seq = self.lessons.get(lesson_id).map_or(1, |l| l.events + 1);
        let event = StoreEvent {
            id: self.next_event_id(),
            lesson_id: lesson_id.to_owned(),
            seq,
            kind: kind.to_owned(),
            actor: actor.to_owned(),
            payload,
            created_at: now,
        };
        apply_event(&mut self.lessons, &event)?;
        self.events.push(event);
        Ok(())
    }
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(super) fn proposal_origin_sha256(lesson: &Lesson, generation: &str, revision: u64) -> String {
    let canonical = json!({
        "tag": RUBRIC_PROPOSAL_TAG,
        "generation": generation,
        "id": lesson.id,
        "revision": revision,
        "proposer": lesson.proposer,
        "claim": lesson.claim,
        "category": lesson.category,
        "op": lesson.op,
        "node_ids": lesson.node_ids,
        "evidence": lesson.evidence.iter().map(EvidenceItem::to_json).collect::<Vec<_>>(),
    });
    let encoded = serde_json::to_vec(&canonical).unwrap_or_default();
    sha256_hex(&encoded)
}

pub(super) fn load_store(cfg: &CoachConfig) -> Result<LessonStore, String> {
    let read = read_bytes(&cfg.store_path, cfg.store_root.as_deref(), MAX_STORE_BYTES);
    match read.state {
        SourceState::Missing => Ok(LessonStore::empty(&cfg.store_path.to_string_lossy())),
        SourceState::Ok => {
            let bytes = read
                .bytes
                .ok_or_else(|| "lesson store bytes missing".to_owned())?;
            if fw_core::coach_sqlite::is_database(&cfg.store_path) {
                let doc = fw_core::coach_sqlite::read(&cfg.store_path, MAX_STORE_BYTES)
                    .map_err(|_| "unreadable lesson database".to_owned())?;
                return parse_store_bytes(doc.to_string().as_bytes());
            }
            parse_store_bytes(&bytes)
        }
        SourceState::UnsafePath => {
            Err("lesson store path rejected (symlink, reparse point, or device path)".to_owned())
        }
        SourceState::TooLarge => Err("lesson store exceeds maximum byte limit".to_owned()),
        other => Err(format!("lesson store unreadable ({})", other.as_str())),
    }
}

pub(super) struct StoreLock(fs::File);

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn store_lock_path(store_path: &Path) -> Option<PathBuf> {
    let parent = store_path.parent()?;
    let name = store_path.file_name()?.to_str()?;
    Some(parent.join(format!(".{name}.oslock")))
}

/// Acquire an exclusive cross-process OS lock on the sidecar `.oslock` file beside `store_path`.
pub(super) fn acquire_store_lock(cfg: &CoachConfig) -> Result<StoreLock, String> {
    if cfg!(windows) && is_windows_device_path(&cfg.store_path) {
        return Err("lesson store path rejected (device path)".to_owned());
    }
    let parent = cfg
        .store_path
        .parent()
        .ok_or_else(|| "lesson store has no parent directory".to_owned())?;
    if !parent.exists() {
        if !is_safe_path(parent, cfg.store_root.as_deref()) {
            return Err("lesson store parent path rejected".to_owned());
        }
        fs::create_dir_all(parent)
            .map_err(|_| "failed to create lesson store directory".to_owned())?;
    }
    let lock_path = store_lock_path(&cfg.store_path)
        .ok_or_else(|| "lesson store lock path invalid".to_owned())?;
    if cfg!(windows) && is_windows_device_path(&lock_path) {
        return Err("lesson store lock path rejected (device path)".to_owned());
    }
    if !is_safe_path(&lock_path, cfg.store_root.as_deref()) {
        return Err("lesson store lock path rejected (symlink or reparse point)".to_owned());
    }

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(&lock_path)
        .map_err(|_| "failed to open lesson store lock file".to_owned())?;
    let meta = file
        .metadata()
        .map_err(|_| "failed to inspect lesson store lock file".to_owned())?;
    if !meta.is_file() || !is_safe_path(&lock_path, cfg.store_root.as_deref()) {
        return Err("lesson store lock path rejected (not a regular file)".to_owned());
    }

    let deadline = Instant::now() + Duration::from_millis(STORE_LOCK_TIMEOUT_MS);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(StoreLock(file)),
            Err(fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err("lesson store is busy (lock timeout)".to_owned());
                }
                thread::sleep(Duration::from_millis(STORE_LOCK_POLL_MS));
            }
            Err(fs::TryLockError::Error(_)) => {
                return Err("failed to acquire lesson store lock".to_owned());
            }
        }
    }
}

/// Atomically persist the append-only lesson store JSON with no symlink/reparse traversal.
pub(super) fn save_store_atomic(cfg: &CoachConfig, store: &LessonStore) -> Result<(), String> {
    if cfg!(windows) && is_windows_device_path(&cfg.store_path) {
        return Err("lesson store path rejected (device path)".to_owned());
    }
    let parent = cfg
        .store_path
        .parent()
        .ok_or_else(|| "lesson store has no parent directory".to_owned())?;
    if !parent.exists() {
        if !is_safe_path(parent, cfg.store_root.as_deref()) {
            return Err("lesson store parent path rejected".to_owned());
        }
        fs::create_dir_all(parent)
            .map_err(|_| "failed to create lesson store directory".to_owned())?;
    }
    if !is_safe_path(&cfg.store_path, cfg.store_root.as_deref()) {
        return Err("lesson store path rejected (symlink or reparse point)".to_owned());
    }

    // Check new events before either backend writes. Historical entries must
    // remain replayable so an owner can retire a disallowed lesson.
    for event in &store.events[store.persisted_events..] {
        if ["claim", "category", "op"]
            .iter()
            .filter_map(|key| event.payload.get(*key)?.as_str())
            .any(|text| !fw_core::coach_sqlite::lesson_text_allowed(text))
        {
            return Err("lesson_text_policy_violation".to_owned());
        }
    }
    let holds_json: Vec<Value> = store
        .rubric_holds
        .iter()
        .map(|(lid, rev)| json!({ "lesson_id": lid, "revision": rev }))
        .collect();
    let doc = json!({
        "schema_version": STORE_SCHEMA_VERSION,
        "generation": store.generation,
        "events": store.events.iter().map(StoreEvent::to_json).collect::<Vec<_>>(),
        "rubric_holds": holds_json
    });
    let mut encoded = serde_json::to_vec_pretty(&doc)
        .map_err(|_| "failed to serialize lesson store".to_owned())?;
    encoded.push(b'\n');
    if encoded.len() > MAX_STORE_BYTES {
        return Err("lesson store exceeds maximum byte limit".to_owned());
    }

    if fw_core::coach_sqlite::is_database(&cfg.store_path) {
        return fw_core::coach_sqlite::append(&cfg.store_path, MAX_STORE_BYTES, &doc, |current| {
            parse_store_bytes(current.to_string().as_bytes()).is_ok_and(|old| {
                old.generation == store.generation
                    && old.events.len() <= store.events.len()
                    && old
                        .events
                        .iter()
                        .zip(&store.events)
                        .all(|(a, b)| a.to_json() == b.to_json())
            })
        })
        .map_err(|_| "lesson database changed or unavailable".to_owned());
    }
    let pid = std::process::id();
    let mut created_tmp: Option<(PathBuf, fs::File)> = None;
    for attempt in 0..TEMP_FILE_MAX_ATTEMPTS {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".coach-lessons.{pid}.{seq}.{attempt}.tmp");
        let tmp_path = parent.join(tmp_name);
        if !is_safe_path(&tmp_path, cfg.store_root.as_deref()) {
            return Err("lesson store temp path rejected".to_owned());
        }
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => {
                created_tmp = Some((tmp_path, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("failed to create temporary lesson store file".to_owned()),
        }
    }
    let (tmp_path, mut file) =
        created_tmp.ok_or_else(|| "failed to allocate temporary lesson store file".to_owned())?;

    let write_res = file.write_all(&encoded).and_then(|()| file.sync_all());
    drop(file);
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err("failed to write temporary lesson store file".to_owned());
    }

    // Re-verify target path right before atomic replace.
    if !is_safe_path(&cfg.store_path, cfg.store_root.as_deref()) {
        let _ = fs::remove_file(&tmp_path);
        return Err("lesson store path changed to unsafe target".to_owned());
    }
    if fs::rename(&tmp_path, &cfg.store_path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err("failed to atomically replace lesson store".to_owned());
    }
    Ok(())
}
