//! Scoped, backup-protected per-project and per-agent Markdown memory file store.
//!
//! Files live strictly under `<state_dir>/memory/` resolved from a server-owned [`MemorySlot`]
//! enum (never client-supplied filesystem paths):
//! - `global/shared.md` (`global__shared`)
//! - `global/agents/<agent_id>.md` (`global__agent__<agent_id>`)
//! - `projects/<project_id>/shared.md` (`project__<project_id>__shared`)
//! - `projects/<project_id>/agents/<agent_id>.md` (`project__<project_id>__agent__<agent_id>`)
//!
//! Locks live under `<state_dir>/memory/locks/` and timestamped `.md.bak` backups under
//! `<state_dir>/memory/backups/` (retaining at most [`MAX_BACKUPS_PER_SLOT`] per slot).
//! Updates require an explicit `expected_sha256` (CAS -> HTTP 409 on conflict); creating a new
//! file requires `create_only: true`.
#![forbid(unsafe_code)]

use crate::{
    http::{
        Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response,
        parse_json_body_with_limit,
    },
    storage::{
        atomic, ensure_dir_no_reparse, read, regular, regular_exists_no_follow, remove_if_present,
        verify_dir_no_reparse,
    },
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

/// Maximum length of a `project_id` or `agent_id`.
pub const MAX_ID_LEN: usize = 64;
/// Maximum byte length of a stored memory file (32 KiB to keep injected context lean).
pub const MAX_MEMORY_FILE_BYTES: usize = 32 * 1024;
/// Maximum HTTP JSON request body size for memory file writes (48 KiB).
pub const MAX_MEMORY_FILE_BODY_BYTES: usize = 48 * 1024;
/// Maximum number of recent `.md.bak` backups retained per slot.
pub const MAX_BACKUPS_PER_SLOT: usize = 10;

pub(crate) const MEMORY_LIST_ALLOW: &str = "GET, HEAD";
pub(crate) const MEMORY_SLOT_ALLOW: &str = "GET, HEAD, PUT";

const MEMORY_DIR: &str = "memory";
const LOCKS_DIR: &str = "locks";
const BACKUPS_DIR: &str = "backups";
const LOCK_WAIT: Duration = Duration::from_millis(500);
const LOCK_POLL: Duration = Duration::from_millis(25);
const MAX_BACKUP_MS_BUMPS: u64 = 1024;

const RESERVED_SCOPE_IDS: [&str; 6] = [
    "shared", "global", "agents", "projects", "locks", "backups",
];

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Server-owned memory slot identifier. Never accepts arbitrary filesystem paths.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum MemorySlot {
    GlobalShared,
    GlobalAgent { agent_id: String },
    ProjectShared { project_id: String },
    ProjectAgent { project_id: String, agent_id: String },
}

impl MemorySlot {
    /// Parse a canonical URL slot key into a validated [`MemorySlot`].
    pub fn parse_key(key: &str) -> Result<Self, MemoryFileError> {
        if key == "global__shared" {
            return Ok(Self::GlobalShared);
        }
        if let Some(agent_id) = key.strip_prefix("global__agent__") {
            validate_id(agent_id, "agent_id")?;
            return Ok(Self::GlobalAgent {
                agent_id: agent_id.to_owned(),
            });
        }
        if let Some(rest) = key.strip_prefix("project__") {
            if let Some(project_id) = rest.strip_suffix("__shared") {
                validate_id(project_id, "project_id")?;
                return Ok(Self::ProjectShared {
                    project_id: project_id.to_owned(),
                });
            }
            if let Some((project_id, agent_id)) = rest.split_once("__agent__") {
                validate_id(project_id, "project_id")?;
                validate_id(agent_id, "agent_id")?;
                return Ok(Self::ProjectAgent {
                    project_id: project_id.to_owned(),
                    agent_id: agent_id.to_owned(),
                });
            }
        }
        Err(MemoryFileError::InvalidInput("invalid memory slot key".into()))
    }

    /// Canonical URL-safe slot key.
    pub fn key(&self) -> String {
        match self {
            Self::GlobalShared => "global__shared".to_owned(),
            Self::GlobalAgent { agent_id } => format!("global__agent__{agent_id}"),
            Self::ProjectShared { project_id } => format!("project__{project_id}__shared"),
            Self::ProjectAgent {
                project_id,
                agent_id,
            } => format!("project__{project_id}__agent__{agent_id}"),
        }
    }

    fn validate(&self) -> Result<(), MemoryFileError> {
        match self {
            Self::GlobalShared => Ok(()),
            Self::GlobalAgent { agent_id } => validate_id(agent_id, "agent_id"),
            Self::ProjectShared { project_id } => validate_id(project_id, "project_id"),
            Self::ProjectAgent {
                project_id,
                agent_id,
            } => {
                validate_id(project_id, "project_id")?;
                validate_id(agent_id, "agent_id")
            }
        }
    }

    fn relative_segments(&self) -> Vec<String> {
        match self {
            Self::GlobalShared => vec!["global".into(), "shared.md".into()],
            Self::GlobalAgent { agent_id } => {
                vec!["global".into(), "agents".into(), format!("{agent_id}.md")]
            }
            Self::ProjectShared { project_id } => {
                vec!["projects".into(), project_id.clone(), "shared.md".into()]
            }
            Self::ProjectAgent {
                project_id,
                agent_id,
            } => vec![
                "projects".into(),
                project_id.clone(),
                "agents".into(),
                format!("{agent_id}.md"),
            ],
        }
    }
}

/// Read/write view of a single memory file slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFileView {
    pub slot_key: String,
    #[serde(flatten)]
    pub slot: MemorySlot,
    pub exists: bool,
    pub content: String,
    pub sha256: Option<String>,
    pub bytes: usize,
    pub updated_at_ms: Option<i64>,
}

/// Summary row returned by `GET /v1/memory-files`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySlotSummary {
    pub slot_key: String,
    #[serde(flatten)]
    pub slot: MemorySlot,
    pub bytes: usize,
    pub sha256: String,
    pub updated_at_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveMemoryFileResult {
    pub backup_created: bool,
    pub memory_file: MemoryFileView,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveMemoryFileRequest {
    content: String,
    #[serde(default)]
    expected_sha256: Option<String>,
    #[serde(default)]
    create_only: bool,
}

#[derive(Debug)]
pub enum MemoryFileError {
    InvalidInput(String),
    ContentTooLarge { bytes: usize, max: usize },
    Conflict { current_sha256: Option<String> },
    Corrupt(String),
    Storage(io::Error),
}

impl fmt::Display for MemoryFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid memory file request: {msg}"),
            Self::ContentTooLarge { bytes, max } => {
                write!(f, "memory file too large ({bytes} > {max} bytes)")
            }
            Self::Conflict { .. } => write!(f, "memory file conflict (SHA-256 mismatch or exists)"),
            Self::Corrupt(msg) => write!(f, "corrupt memory file: {msg}"),
            Self::Storage(err) => write!(f, "memory file storage error: {err}"),
        }
    }
}

impl std::error::Error for MemoryFileError {}

impl From<io::Error> for MemoryFileError {
    fn from(err: io::Error) -> Self {
        Self::Storage(err)
    }
}

/// Validate a `project_id` or `agent_id`: `[a-z0-9][a-z0-9_-]{0,63}`, no double underscores
/// (reserved as slot delimiter), no reserved scope names, and no Windows DOS device names.
pub fn validate_id(id: &str, label: &str) -> Result<(), MemoryFileError> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(MemoryFileError::InvalidInput(format!(
            "{label} must be 1..={MAX_ID_LEN} bytes"
        )));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(MemoryFileError::InvalidInput(format!(
            "{label} must start with [a-z0-9]"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(MemoryFileError::InvalidInput(format!(
            "{label} contains invalid characters"
        )));
    }
    if id.contains("__") {
        return Err(MemoryFileError::InvalidInput(format!(
            "{label} must not contain '__'"
        )));
    }
    if RESERVED_SCOPE_IDS.contains(&id) || WINDOWS_RESERVED_NAMES.contains(&id) {
        return Err(MemoryFileError::InvalidInput(format!(
            "{label} uses a reserved name"
        )));
    }
    Ok(())
}

fn validate_content(content: &str) -> Result<(), MemoryFileError> {
    if content.len() > MAX_MEMORY_FILE_BYTES {
        return Err(MemoryFileError::ContentTooLarge {
            bytes: content.len(),
            max: MAX_MEMORY_FILE_BYTES,
        });
    }
    if content.as_bytes().contains(&0) {
        return Err(MemoryFileError::InvalidInput(
            "content must not contain NUL bytes".into(),
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sha256_matches(expected: &str, actual: &str) -> bool {
    is_valid_sha256_hex(expected) && expected.eq_ignore_ascii_case(actual)
}

fn parse_backup_timestamp(file_name: &str, slot_key: &str) -> Option<u64> {
    let rest = file_name
        .strip_prefix(slot_key)?
        .strip_prefix('.')?
        .strip_suffix(".md.bak")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u64>().ok()
}

fn next_backup_path(
    backups_dir: &Path,
    slot_key: &str,
    now_ms: u64,
) -> Result<PathBuf, MemoryFileError> {
    for offset in 0..MAX_BACKUP_MS_BUMPS {
        let ts = now_ms.saturating_add(offset);
        let candidate = backups_dir.join(format!("{slot_key}.{ts}.md.bak"));
        if !regular_exists_no_follow(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(MemoryFileError::Storage(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "exhausted backup timestamp slots",
    )))
}

fn prune_backups(
    backups_dir: &Path,
    slot_key: &str,
    max_keep: usize,
) -> Result<(), MemoryFileError> {
    verify_dir_no_reparse(backups_dir)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(backups_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(ts) = parse_backup_timestamp(name_str, slot_key) {
            entries.push((ts, entry.path()));
        }
    }
    if entries.len() <= max_keep {
        return Ok(());
    }
    entries.sort_by(|(a, pa), (b, pb)| a.cmp(b).then_with(|| pa.cmp(pb)));
    let to_remove = entries.len() - max_keep;
    for (_, path) in entries.into_iter().take(to_remove) {
        remove_if_present(&path)?;
    }
    Ok(())
}

/// Persistent store for scoped Markdown memory files under `<state_dir>/memory/`.
#[derive(Clone, Debug)]
pub struct MemoryFileStore {
    root: PathBuf,
}

impl MemoryFileStore {
    /// Construct a store rooted at `<state_dir>/memory/`.
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        Self {
            root: state_dir.as_ref().join(MEMORY_DIR),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn locks_dir(&self) -> PathBuf {
        self.root.join(LOCKS_DIR)
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.root.join(BACKUPS_DIR)
    }

    fn resolve_path(&self, slot: &MemorySlot) -> Result<(Vec<PathBuf>, PathBuf), MemoryFileError> {
        slot.validate()?;
        let segs = slot.relative_segments();
        let mut dirs = vec![self.root.clone()];
        let mut cur = self.root.clone();
        for seg in &segs[..segs.len() - 1] {
            cur = cur.join(seg);
            dirs.push(cur.clone());
        }
        let file = cur.join(&segs[segs.len() - 1]);
        Ok((dirs, file))
    }

    /// Read a memory slot. Missing slots return `exists: false` with empty content and `sha256: None`.
    pub fn get(&self, slot: &MemorySlot) -> Result<MemoryFileView, MemoryFileError> {
        let (dirs, path) = self.resolve_path(slot)?;
        for dir in &dirs {
            if dir.exists() {
                verify_dir_no_reparse(dir)?;
            } else {
                return Ok(MemoryFileView {
                    slot_key: slot.key(),
                    slot: slot.clone(),
                    exists: false,
                    content: String::new(),
                    sha256: None,
                    bytes: 0,
                    updated_at_ms: None,
                });
            }
        }
        if !regular_exists_no_follow(&path)? {
            return Ok(MemoryFileView {
                slot_key: slot.key(),
                slot: slot.clone(),
                exists: false,
                content: String::new(),
                sha256: None,
                bytes: 0,
                updated_at_ms: None,
            });
        }
        let (file, meta) = regular(&path, OpenOptions::new().read(true))?;
        let mut bytes = Vec::new();
        file.take(MAX_MEMORY_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_MEMORY_FILE_BYTES {
            return Err(MemoryFileError::Corrupt(
                "stored memory file exceeds size limit".into(),
            ));
        }
        if bytes.contains(&0) {
            return Err(MemoryFileError::Corrupt(
                "stored memory file contains NUL byte".into(),
            ));
        }
        let sha256 = sha256_hex(&bytes);
        let content = String::from_utf8(bytes)
            .map_err(|_| MemoryFileError::Corrupt("stored memory file is not valid UTF-8".into()))?;
        let updated_at_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_millis()).ok());
        Ok(MemoryFileView {
            slot_key: slot.key(),
            slot: slot.clone(),
            exists: true,
            bytes: content.len(),
            content,
            sha256: Some(sha256),
            updated_at_ms,
        })
    }

    /// Write a memory slot atomically.
    ///
    /// - Existing files REQUIRE `expected_sha256` (and `create_only == false`) and produce a
    ///   timestamped backup under `<state_dir>/memory/backups/` before overwrite.
    /// - New files REQUIRE `create_only == true` and `expected_sha256 == None`.
    pub fn save(
        &self,
        slot: &MemorySlot,
        content: &str,
        expected_sha256: Option<&str>,
        create_only: bool,
        now_ms: i64,
    ) -> Result<SaveMemoryFileResult, MemoryFileError> {
        slot.validate()?;
        validate_content(content)?;
        if now_ms < 0 {
            return Err(MemoryFileError::InvalidInput(
                "now_ms must be non-negative".into(),
            ));
        }
        if create_only && expected_sha256.is_some() {
            return Err(MemoryFileError::InvalidInput(
                "create_only cannot be combined with expected_sha256".into(),
            ));
        }
        if let Some(expected) = expected_sha256
            && !is_valid_sha256_hex(expected)
        {
            return Err(MemoryFileError::InvalidInput(
                "expected_sha256 must be 64 hex characters".into(),
            ));
        }

        let (dirs, file_path) = self.resolve_path(slot)?;
        for dir in &dirs {
            ensure_dir_no_reparse(dir)?;
        }
        let locks_dir = self.locks_dir();
        let backups_dir = self.backups_dir();
        ensure_dir_no_reparse(&locks_dir)?;
        ensure_dir_no_reparse(&backups_dir)?;

        let slot_key = slot.key();
        let lock_path = locks_dir.join(format!("{slot_key}.lock"));
        let _lock = fw_core::storage::lock_sidecar(&lock_path, LOCK_WAIT, LOCK_POLL)?;

        let backup_created = if regular_exists_no_follow(&file_path)? {
            let existing_bytes = read(&file_path, MAX_MEMORY_FILE_BYTES)?;
            let current_sha = sha256_hex(&existing_bytes);
            if create_only {
                return Err(MemoryFileError::Conflict {
                    current_sha256: Some(current_sha),
                });
            }
            let Some(expected) = expected_sha256 else {
                return Err(MemoryFileError::Conflict {
                    current_sha256: Some(current_sha),
                });
            };
            if !sha256_matches(expected, &current_sha) {
                return Err(MemoryFileError::Conflict {
                    current_sha256: Some(current_sha),
                });
            }
            let backup_path = next_backup_path(&backups_dir, &slot_key, now_ms as u64)?;
            atomic(&backup_path, &existing_bytes, None)?;
            prune_backups(&backups_dir, &slot_key, MAX_BACKUPS_PER_SLOT)?;
            true
        } else {
            if !create_only || expected_sha256.is_some() {
                return Err(MemoryFileError::Conflict {
                    current_sha256: None,
                });
            }
            false
        };

        atomic(&file_path, content.as_bytes(), None)?;
        let new_sha = sha256_hex(content.as_bytes());
        Ok(SaveMemoryFileResult {
            backup_created,
            memory_file: MemoryFileView {
                slot_key,
                slot: slot.clone(),
                exists: true,
                bytes: content.len(),
                content: content.to_owned(),
                sha256: Some(new_sha),
                updated_at_ms: Some(now_ms),
            },
        })
    }

    /// List all existing valid memory slots under `<state_dir>/memory/` (excluding `locks/` and `backups/`).
    pub fn list(&self) -> Result<Vec<MemorySlotSummary>, MemoryFileError> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        verify_dir_no_reparse(&self.root)?;
        let mut slots = Vec::new();
        let global_shared = MemorySlot::GlobalShared;
        if let Ok(v) = self.get(&global_shared)
            && v.exists
            && let Some(sha) = v.sha256
        {
            slots.push(MemorySlotSummary {
                slot_key: v.slot_key,
                slot: v.slot,
                bytes: v.bytes,
                sha256: sha,
                updated_at_ms: v.updated_at_ms,
            });
        }
        let global_agents = self.root.join("global").join("agents");
        if global_agents.exists() {
            verify_dir_no_reparse(&global_agents)?;
            for entry in fs::read_dir(&global_agents)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".md")) else {
                    continue;
                };
                if validate_id(stem, "agent_id").is_ok() {
                    let slot = MemorySlot::GlobalAgent {
                        agent_id: stem.to_owned(),
                    };
                    if let Ok(v) = self.get(&slot)
                        && v.exists
                        && let Some(sha) = v.sha256
                    {
                        slots.push(MemorySlotSummary {
                            slot_key: v.slot_key,
                            slot: v.slot,
                            bytes: v.bytes,
                            sha256: sha,
                            updated_at_ms: v.updated_at_ms,
                        });
                    }
                }
            }
        }
        let projects_dir = self.root.join("projects");
        if projects_dir.exists() {
            verify_dir_no_reparse(&projects_dir)?;
            for proj_entry in fs::read_dir(&projects_dir)? {
                let proj_entry = proj_entry?;
                let Some(project_id) = proj_entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if validate_id(&project_id, "project_id").is_err() {
                    continue;
                }
                let pdir = proj_entry.path();
                if !pdir.is_dir() {
                    continue;
                }
                verify_dir_no_reparse(&pdir)?;
                let shared_slot = MemorySlot::ProjectShared {
                    project_id: project_id.clone(),
                };
                if let Ok(v) = self.get(&shared_slot)
                    && v.exists
                    && let Some(sha) = v.sha256
                {
                    slots.push(MemorySlotSummary {
                        slot_key: v.slot_key,
                        slot: v.slot,
                        bytes: v.bytes,
                        sha256: sha,
                        updated_at_ms: v.updated_at_ms,
                    });
                }
                let agents_dir = pdir.join("agents");
                if agents_dir.exists() {
                    verify_dir_no_reparse(&agents_dir)?;
                    for agent_entry in fs::read_dir(&agents_dir)? {
                        let agent_entry = agent_entry?;
                        let name = agent_entry.file_name();
                        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".md")) else {
                            continue;
                        };
                        if validate_id(stem, "agent_id").is_ok() {
                            let slot = MemorySlot::ProjectAgent {
                                project_id: project_id.clone(),
                                agent_id: stem.to_owned(),
                            };
                            if let Ok(v) = self.get(&slot)
                                && v.exists
                                && let Some(sha) = v.sha256
                            {
                                slots.push(MemorySlotSummary {
                                    slot_key: v.slot_key,
                                    slot: v.slot,
                                    bytes: v.bytes,
                                    sha256: sha,
                                    updated_at_ms: v.updated_at_ms,
                                });
                            }
                        }
                    }
                }
            }
        }
        slots.sort_by(|a, b| a.slot_key.cmp(&b.slot_key));
        Ok(slots)
    }
}

fn map_error(err: MemoryFileError) -> Response {
    match err {
        MemoryFileError::InvalidInput(_) => error(400, "invalid_request"),
        MemoryFileError::ContentTooLarge { .. } => error(413, "payload_too_large"),
        MemoryFileError::Conflict { current_sha256 } => json_response(
            409,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": { "code": "conflict", "current_sha256": current_sha256 },
            }),
        ),
        MemoryFileError::Corrupt(_) => error(503, "memory_file_corrupt"),
        MemoryFileError::Storage(_) => error(503, "memory_file_storage_unavailable"),
    }
}

/// Handle `GET` / `HEAD` `/v1/memory-files`.
pub(crate) fn respond_memory_list(
    head: &Head<'_>,
    store: Option<&MemoryFileStore>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD") {
        return error_with_allow(405, "method_not_allowed", Some(MEMORY_LIST_ALLOW));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "memory_files_unavailable");
    };
    match store.list() {
        Ok(files) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "memory_files": files,
            }),
        ),
        Err(err) => map_error(err),
    }
}

/// Handle `GET` / `HEAD` / `PUT` `/v1/memory-files/<slot_key>`.
pub(crate) fn respond_memory_slot(
    head: &Head<'_>,
    slot_key: &str,
    store: Option<&MemoryFileStore>,
    now: DateTime<Utc>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD" | "PUT") {
        return error_with_allow(405, "method_not_allowed", Some(MEMORY_SLOT_ALLOW));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Ok(slot) = MemorySlot::parse_key(slot_key) else {
        return error(400, "invalid_memory_slot");
    };
    let Some(store) = store else {
        return error(503, "memory_files_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.get(&slot) {
            Ok(view) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "memory_file": view,
                }),
            ),
            Err(err) => map_error(err),
        },
        "PUT" => {
            let req: SaveMemoryFileRequest =
                match parse_json_body_with_limit(head.body, MAX_MEMORY_FILE_BODY_BYTES) {
                    Ok(parsed) => parsed,
                    Err(resp) => return resp,
                };
            match store.save(
                &slot,
                &req.content,
                req.expected_sha256.as_deref(),
                req.create_only,
                now.timestamp_millis(),
            ) {
                Ok(saved) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "backup_created": saved.backup_created,
                        "memory_file": saved.memory_file,
                    }),
                ),
                Err(err) => map_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(MEMORY_SLOT_ALLOW)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::{RedirectFixture, temp_root};

    #[test]
    fn parses_valid_slots_and_rejects_traversal_and_reserved_names() {
        assert_eq!(
            MemorySlot::parse_key("global__shared").unwrap(),
            MemorySlot::GlobalShared
        );
        assert_eq!(
            MemorySlot::parse_key("global__agent__neon").unwrap(),
            MemorySlot::GlobalAgent {
                agent_id: "neon".into()
            }
        );
        assert_eq!(
            MemorySlot::parse_key("project__orbis__shared").unwrap(),
            MemorySlot::ProjectShared {
                project_id: "orbis".into()
            }
        );
        assert_eq!(
            MemorySlot::parse_key("project__orbis__agent__astra").unwrap(),
            MemorySlot::ProjectAgent {
                project_id: "orbis".into(),
                agent_id: "astra".into()
            }
        );
        for bad in [
            "",
            "../etc/passwd",
            "global__agent__con",
            "global__agent__shared",
            "project__orbis__agent__a__b",
            "project__Upper__shared",
            "project__nul__shared",
            "unknown__slot",
        ] {
            assert!(MemorySlot::parse_key(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn enforces_create_only_and_mandatory_sha256_cas_with_crlf_preservation() {
        let store = MemoryFileStore::new(temp_root("fw-mem-cas"));
        let slot = MemorySlot::ProjectShared {
            project_id: "orbis".into(),
        };
        assert!(!store.get(&slot).unwrap().exists);

        // Creating without create_only fails with Conflict
        assert!(matches!(
            store.save(&slot, "hello\r\n", None, false, 1000),
            Err(MemoryFileError::Conflict {
                current_sha256: None
            })
        ));

        // Create succeeds and preserves raw CRLF bytes
        let created = store.save(&slot, "hello\r\n", None, true, 1000).unwrap();
        assert!(!created.backup_created);
        assert_eq!(created.memory_file.content, "hello\r\n");
        let sha1 = created.memory_file.sha256.clone().unwrap();

        // Second create_only fails with 409 carrying current SHA
        assert!(matches!(
            store.save(&slot, "dup", None, true, 2000),
            Err(MemoryFileError::Conflict { current_sha256: Some(ref s) }) if s == &sha1
        ));

        // Update without expected_sha256 fails with Conflict
        assert!(matches!(
            store.save(&slot, "v2", None, false, 2000),
            Err(MemoryFileError::Conflict { current_sha256: Some(ref s) }) if s == &sha1
        ));

        // Update with matching expected_sha256 succeeds and creates a backup
        let updated = store
            .save(&slot, "v2\r\n", Some(&sha1), false, 3000)
            .unwrap();
        assert!(updated.backup_created);
        assert_eq!(updated.memory_file.content, "v2\r\n");
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn prunes_backups_without_touching_prefix_sibling_slots() {
        let store = MemoryFileStore::new(temp_root("fw-mem-prune"));
        let alpha = MemorySlot::GlobalAgent {
            agent_id: "alpha".into(),
        };
        let alpha_b = MemorySlot::GlobalAgent {
            agent_id: "alpha-b".into(),
        };

        let mut sha_a = store
            .save(&alpha, "a0", None, true, 100)
            .unwrap()
            .memory_file
            .sha256
            .unwrap();
        let sha_b = store
            .save(&alpha_b, "b0", None, true, 100)
            .unwrap()
            .memory_file
            .sha256
            .unwrap();
        let _ = store
            .save(&alpha_b, "b1", Some(&sha_b), false, 200)
            .unwrap();

        for i in 1..=14 {
            sha_a = store
                .save(&alpha, &format!("a{i}"), Some(&sha_a), false, 1000 + i)
                .unwrap()
                .memory_file
                .sha256
                .unwrap();
        }

        let backups: Vec<String> = fs::read_dir(store.backups_dir())
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().to_str().map(str::to_owned))
            .collect();
        let a_count = backups
            .iter()
            .filter(|n| parse_backup_timestamp(n, &alpha.key()).is_some())
            .count();
        let b_count = backups
            .iter()
            .filter(|n| parse_backup_timestamp(n, &alpha_b.key()).is_some())
            .count();
        assert_eq!(a_count, MAX_BACKUPS_PER_SLOT);
        assert_eq!(b_count, 1);
    }

    #[test]
    fn rejects_oversized_content_and_redirected_roots() {
        let store = MemoryFileStore::new(temp_root("fw-mem-limits"));
        let slot = MemorySlot::GlobalShared;
        let huge = "x".repeat(MAX_MEMORY_FILE_BYTES + 1);
        assert!(matches!(
            store.save(&slot, &huge, None, true, 1),
            Err(MemoryFileError::ContentTooLarge { .. })
        ));
        assert!(matches!(
            store.save(&slot, "bad\0nul", None, true, 1),
            Err(MemoryFileError::InvalidInput(_))
        ));

        let fixture = RedirectFixture::new("fw-mem-redirect");
        let bad_store = MemoryFileStore::new(&fixture.link);
        assert!(bad_store.save(&slot, "nope", None, true, 1).is_err());
    }
}
