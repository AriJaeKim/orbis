//! Persistent, backup-protected project design doc storage and HTTP handlers.
//!
//! Design docs live under `<state_dir>/design-docs/<project_id>.md`, with automatic
//! timestamped backups written to `<state_dir>/design-docs/backups/<project_id>.<ms>.md.bak`
//! before every overwrite (retaining at most [`MAX_BACKUPS_PER_PROJECT`] recent backups).
//! Every filesystem operation verifies no symlinks or Windows reparse points exist in
//! the directory/file chain and writes atomically via [`crate::storage::atomic`].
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

/// Maximum byte length of a `project_id` (`[a-z0-9][a-z0-9_-]{0,63}`).
pub const MAX_PROJECT_ID_LEN: usize = 64;
/// Maximum byte length of a stored Markdown design doc (256 KiB).
pub const MAX_DESIGN_DOC_BYTES: usize = 256 * 1024;
/// Maximum HTTP JSON request body size for design doc writes (300 KiB).
pub const MAX_DESIGN_DOC_BODY_BYTES: usize = 300 * 1024;
/// Maximum number of recent `.md.bak` backups retained per project.
pub const MAX_BACKUPS_PER_PROJECT: usize = 10;

pub(crate) const DESIGN_DOC_ALLOW: &str = "GET, HEAD, PUT, POST";
const DESIGN_DOCS_DIR: &str = "design-docs";
const BACKUPS_DIR: &str = "backups";
const LOCK_WAIT: Duration = Duration::from_millis(500);
const LOCK_POLL: Duration = Duration::from_millis(25);
const MAX_BACKUP_MS_BUMPS: u64 = 1024;

/// Windows reserved DOS device stems that must never be used as file stems.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Read/write projection of a project's design document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignDocView {
    pub project_id: String,
    pub exists: bool,
    pub content: String,
    pub sha256: Option<String>,
    pub bytes: usize,
    pub updated_at_ms: Option<i64>,
}

/// Result returned by [`DesignDocStore::save`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveDesignDocResult {
    pub backup_created: bool,
    pub design_doc: DesignDocView,
}

/// Strict JSON body accepted by `PUT` / `POST /v1/projects/{id}/design-doc`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveDesignDocRequest {
    pub content: String,
    #[serde(default)]
    pub expected_sha256: Option<String>,
}

/// Errors produced by [`DesignDocStore`].
#[derive(Debug)]
pub enum DesignDocError {
    InvalidInput(String),
    ContentTooLarge { bytes: usize, max_bytes: usize },
    Conflict { current_sha256: Option<String> },
    Corrupt(String),
    Storage(io::Error),
}

impl fmt::Display for DesignDocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid design doc input: {msg}"),
            Self::ContentTooLarge { bytes, max_bytes } => {
                write!(f, "design doc content is {bytes} bytes (max {max_bytes})")
            }
            Self::Conflict { .. } => f.write_str("design doc expected_sha256 mismatch"),
            Self::Corrupt(msg) => write!(f, "corrupt design doc: {msg}"),
            Self::Storage(err) => write!(f, "design doc storage error: {err}"),
        }
    }
}

impl std::error::Error for DesignDocError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for DesignDocError {
    fn from(err: io::Error) -> Self {
        Self::Storage(err)
    }
}

/// Validate a `project_id` strictly against `[a-z0-9][a-z0-9_-]{0,63}` and reject
/// traversal, separators, control characters, NUL bytes, and Windows device names.
pub fn validate_project_id(project_id: &str) -> Result<(), DesignDocError> {
    crate::ports::projects::validate_design_id(project_id).map_err(DesignDocError::InvalidInput)
}

/// Validate design doc content bounds and reject embedded NUL bytes.
pub fn validate_content(content: &str) -> Result<(), DesignDocError> {
    if content.len() > MAX_DESIGN_DOC_BYTES {
        return Err(DesignDocError::ContentTooLarge {
            bytes: content.len(),
            max_bytes: MAX_DESIGN_DOC_BYTES,
        });
    }
    if content.as_bytes().contains(&0) {
        return Err(DesignDocError::InvalidInput(
            "design doc content must not contain NUL bytes".into(),
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sha256_matches(expected: &str, current: &str) -> bool {
    expected.len() == 64
        && expected.bytes().all(|b| b.is_ascii_hexdigit())
        && expected.eq_ignore_ascii_case(current)
}

fn next_backup_path(
    backups_dir: &Path,
    project_id: &str,
    base_ms: u64,
) -> Result<PathBuf, DesignDocError> {
    for offset in 0..=MAX_BACKUP_MS_BUMPS {
        let candidate_ms = base_ms.saturating_add(offset);
        let path = backups_dir.join(format!("{project_id}.{candidate_ms}.md.bak"));
        if !regular_exists_no_follow(&path)? {
            return Ok(path);
        }
    }
    Err(DesignDocError::Storage(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to allocate unique backup timestamp",
    )))
}

fn parse_backup_timestamp(file_name: &str, project_id: &str) -> Option<u64> {
    let rest = file_name
        .strip_prefix(project_id)?
        .strip_prefix('.')?
        .strip_suffix(".md.bak")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u64>().ok()
}

fn prune_backups(
    backups_dir: &Path,
    project_id: &str,
    max_keep: usize,
) -> Result<(), DesignDocError> {
    verify_dir_no_reparse(backups_dir)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(backups_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(ts) = parse_backup_timestamp(name_str, project_id) {
            entries.push((ts, entry.path()));
        }
    }
    if entries.len() <= max_keep {
        return Ok(());
    }
    entries
        .sort_by(|(ts_a, path_a), (ts_b, path_b)| ts_a.cmp(ts_b).then_with(|| path_a.cmp(path_b)));
    let to_remove = entries.len() - max_keep;
    for (_, path) in entries.into_iter().take(to_remove) {
        remove_if_present(&path)?;
    }
    Ok(())
}

/// Persistent store for per-project Markdown design docs under `<state_dir>/design-docs/`.
#[derive(Clone, Debug)]
pub struct DesignDocStore {
    root: PathBuf,
}

impl DesignDocStore {
    /// Construct a store rooted at `<state_dir>/design-docs/`.
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        Self {
            root: state_dir.as_ref().join(DESIGN_DOCS_DIR),
        }
    }

    /// Construct and eagerly ensure `<state_dir>/design-docs/` and `backups/` exist without
    /// symlinks or Windows reparse points.
    pub fn open(state_dir: impl AsRef<Path>) -> Result<Self, DesignDocError> {
        let store = Self::new(state_dir);
        ensure_dir_no_reparse(&store.root)?;
        ensure_dir_no_reparse(&store.backups_dir())?;
        Ok(store)
    }

    /// Root directory (`<state_dir>/design-docs/`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Backup directory (`<state_dir>/design-docs/backups/`).
    pub fn backups_dir(&self) -> PathBuf {
        self.root.join(BACKUPS_DIR)
    }

    /// Validated path `<state_dir>/design-docs/<project_id>.md`.
    pub fn doc_path(&self, project_id: &str) -> Result<PathBuf, DesignDocError> {
        validate_project_id(project_id)?;
        Ok(self.root.join(format!("{project_id}.md")))
    }

    /// Read a project's design doc. Missing files return `exists: false` with empty content
    /// and `sha256: None` / `updated_at_ms: None`; symlinks, reparse points, and corrupt files
    /// fail closed.
    pub fn get(&self, project_id: &str) -> Result<DesignDocView, DesignDocError> {
        validate_project_id(project_id)?;
        verify_dir_no_reparse(&self.root)?;
        let path = self.root.join(format!("{project_id}.md"));
        if !regular_exists_no_follow(&path)? {
            return Ok(DesignDocView {
                project_id: project_id.to_owned(),
                exists: false,
                content: String::new(),
                sha256: None,
                bytes: 0,
                updated_at_ms: None,
            });
        }
        let (file, meta) = regular(&path, OpenOptions::new().read(true))?;
        let mut bytes = Vec::new();
        file.take(MAX_DESIGN_DOC_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_DESIGN_DOC_BYTES {
            return Err(DesignDocError::Corrupt(
                "stored design doc exceeds size limit".into(),
            ));
        }
        if bytes.contains(&0) {
            return Err(DesignDocError::Corrupt(
                "stored design doc contains NUL byte".into(),
            ));
        }
        let content = String::from_utf8(bytes)
            .map_err(|_| DesignDocError::Corrupt("stored design doc is not valid UTF-8".into()))?;
        let sha256 = sha256_hex(content.as_bytes());
        let updated_at_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_millis()).ok());
        Ok(DesignDocView {
            project_id: project_id.to_owned(),
            exists: true,
            bytes: content.len(),
            content,
            sha256: Some(sha256),
            updated_at_ms,
        })
    }

    /// Write a project's design doc atomically, checking `expected_sha256` if supplied and
    /// creating a timestamped backup under `backups/<project_id>.<ms>.md.bak` before any
    /// overwrite (retaining at most [`MAX_BACKUPS_PER_PROJECT`] backups).
    pub fn save(
        &self,
        project_id: &str,
        content: &str,
        expected_sha256: Option<&str>,
        now_ms: i64,
    ) -> Result<SaveDesignDocResult, DesignDocError> {
        validate_project_id(project_id)?;
        validate_content(content)?;
        if now_ms < 0 {
            return Err(DesignDocError::InvalidInput(
                "now_ms must be non-negative".into(),
            ));
        }
        ensure_dir_no_reparse(&self.root)?;
        let backups_dir = self.backups_dir();
        ensure_dir_no_reparse(&backups_dir)?;

        let lock_path = self.root.join(format!("{project_id}.md.lock"));
        let _lock = fw_core::storage::lock_sidecar(&lock_path, LOCK_WAIT, LOCK_POLL)?;

        let doc_path = self.root.join(format!("{project_id}.md"));
        let backup_created = if regular_exists_no_follow(&doc_path)? {
            let existing_bytes = read(&doc_path, MAX_DESIGN_DOC_BYTES)?;
            let current_sha = sha256_hex(&existing_bytes);
            if let Some(expected) = expected_sha256
                && !sha256_matches(expected, &current_sha)
            {
                return Err(DesignDocError::Conflict {
                    current_sha256: Some(current_sha),
                });
            }
            let backup_path = next_backup_path(&backups_dir, project_id, now_ms as u64)?;
            atomic(&backup_path, &existing_bytes, None)?;
            prune_backups(&backups_dir, project_id, MAX_BACKUPS_PER_PROJECT)?;
            true
        } else {
            if expected_sha256.is_some() {
                return Err(DesignDocError::Conflict {
                    current_sha256: None,
                });
            }
            false
        };

        atomic(&doc_path, content.as_bytes(), None)?;
        let new_sha = sha256_hex(content.as_bytes());
        Ok(SaveDesignDocResult {
            backup_created,
            design_doc: DesignDocView {
                project_id: project_id.to_owned(),
                exists: true,
                bytes: content.len(),
                content: content.to_owned(),
                sha256: Some(new_sha),
                updated_at_ms: Some(now_ms),
            },
        })
    }
}

fn map_design_doc_error(err: DesignDocError) -> Response {
    match err {
        DesignDocError::InvalidInput(_) => error(400, "invalid_request"),
        DesignDocError::ContentTooLarge { .. } => error(413, "payload_too_large"),
        DesignDocError::Conflict { .. } => error(409, "conflict"),
        DesignDocError::Corrupt(_) => error(503, "design_doc_corrupt"),
        DesignDocError::Storage(_) => error(503, "design_doc_storage_unavailable"),
    }
}

/// Handle `GET` / `HEAD` / `PUT` / `POST` `/v1/projects/{id}/design-doc`.
///
/// Bearer authentication and body caps are enforced upstream in [`fw_http_proto::preflight_head`].
pub(crate) fn respond_design_doc(
    head: &Head<'_>,
    project_id: &str,
    store: Option<&DesignDocStore>,
    now: DateTime<Utc>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD" | "PUT" | "POST") {
        return error_with_allow(405, "method_not_allowed", Some(DESIGN_DOC_ALLOW));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if validate_project_id(project_id).is_err() {
        return error(400, "invalid_project_id");
    }
    let Some(store) = store else {
        return error(503, "design_docs_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.get(project_id) {
            Ok(view) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "design_doc": view,
                }),
            ),
            Err(err) => map_design_doc_error(err),
        },
        "PUT" | "POST" => {
            let req: SaveDesignDocRequest =
                match parse_json_body_with_limit(head.body, MAX_DESIGN_DOC_BODY_BYTES) {
                    Ok(parsed) => parsed,
                    Err(resp) => return resp,
                };
            match store.save(
                project_id,
                &req.content,
                req.expected_sha256.as_deref(),
                now.timestamp_millis(),
            ) {
                Ok(saved) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "backup_created": saved.backup_created,
                        "design_doc": saved.design_doc,
                    }),
                ),
                Err(err) => map_design_doc_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(DESIGN_DOC_ALLOW)),
    }
}

#[cfg(test)]
mod tests;
