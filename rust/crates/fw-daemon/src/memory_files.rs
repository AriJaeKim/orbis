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

use crate::storage::{
    atomic, ensure_dir_no_reparse, read, regular, regular_exists_no_follow, remove_if_present,
    verify_dir_no_reparse,
};
use chrono::{DateTime, Utc};
use fw_http_proto::{
    Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response,
    parse_json_body_with_limit,
};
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

const RESERVED_SCOPE_IDS: [&str; 6] =
    ["shared", "global", "agents", "projects", "locks", "backups"];

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Server-owned memory slot identifier. Never accepts arbitrary filesystem paths.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum MemorySlot {
    GlobalShared,
    GlobalAgent {
        agent_id: String,
    },
    ProjectShared {
        project_id: String,
    },
    ProjectAgent {
        project_id: String,
        agent_id: String,
    },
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
        Err(MemoryFileError::InvalidInput(
            "invalid memory slot key".into(),
        ))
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

#[cfg(test)]
mod tests;

include!("memory_files/store.rs");
