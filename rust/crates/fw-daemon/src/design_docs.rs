//! Persistent, backup-protected project design doc storage and HTTP handlers.
//!
//! Design docs live under `<state_dir>/design-docs/<project_id>.md`, with automatic
//! timestamped backups written to `<state_dir>/design-docs/backups/<project_id>.<ms>.md.bak`
//! before every overwrite (retaining at most [`MAX_BACKUPS_PER_PROJECT`] recent backups).
//! Every filesystem operation verifies no symlinks or Windows reparse points exist in
//! the directory/file chain and writes atomically via [`crate::storage::atomic`].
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
    if project_id.is_empty() || project_id.len() > MAX_PROJECT_ID_LEN {
        return Err(DesignDocError::InvalidInput(
            "project_id must be 1..=64 characters".into(),
        ));
    }
    let bytes = project_id.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(DesignDocError::InvalidInput(
            "project_id must start with [a-z0-9]".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(DesignDocError::InvalidInput(
            "project_id may only contain [a-z0-9_-]".into(),
        ));
    }
    if WINDOWS_RESERVED_NAMES.contains(&project_id) {
        return Err(DesignDocError::InvalidInput(
            "project_id must not be a reserved device name".into(),
        ));
    }
    Ok(())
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

fn next_backup_path(backups_dir: &Path, project_id: &str, base_ms: u64) -> Result<PathBuf, DesignDocError> {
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
    entries.sort_by(|(ts_a, path_a), (ts_b, path_b)| ts_a.cmp(ts_b).then_with(|| path_a.cmp(path_b)));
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
/// Bearer authentication and body caps are enforced upstream in [`crate::http::preflight_head`].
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
mod tests {
    use super::*;
    use crate::http::{BearerToken, LoopbackServer, Snapshot, route_with_design_docs};
    use crate::storage::tests::{RedirectFixture, create_dir_redirect, remove_dir_redirect, temp_root};
    use serde_json::Value;
    use std::{
        io::{Read, Write},
        net::TcpStream,
        thread,
    };

    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn test_token() -> BearerToken {
        BearerToken::new(TEST_TOKEN).expect("valid test token")
    }

    fn empty_snap() -> (Value, Value) {
        (json!({}), json!({}))
    }

    fn req_bytes(method: &str, path: &str, auth: Option<&str>, body: &str) -> Vec<u8> {
        let mut s = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        if let Some(a) = auth {
            s.push_str(&format!("Authorization: {a}\r\n"));
        }
        if matches!(method, "POST" | "PUT" | "PATCH") || !body.is_empty() {
            s.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        s.push_str("\r\n");
        s.push_str(body);
        s.into_bytes()
    }

    fn parse_body(resp: &Response) -> Value {
        serde_json::from_slice(&resp.body).expect("JSON response body")
    }

    #[test]
    fn validate_project_id_enforces_strict_pattern_and_rejects_traversal() {
        let max_id = "a".repeat(MAX_PROJECT_ID_LEN);
        for ok in ["a", "0", "fleet-watch", "proj_01-alpha", max_id.as_str()] {
            assert!(validate_project_id(ok).is_ok(), "expected ok for {ok}");
        }
        let too_long = "a".repeat(MAX_PROJECT_ID_LEN + 1);
        for bad in [
            "",
            ".",
            "..",
            "../secret",
            "a/b",
            "a\\b",
            "a..b",
            "a.md",
            "-leading",
            "_leading",
            "Uppercase",
            "has space",
            "has%2fslash",
            "has\0nul",
            "has\nnewline",
            "con",
            "nul",
            "com1",
            "lpt9",
            too_long.as_str(),
        ] {
            assert!(validate_project_id(bad).is_err(), "expected reject for {bad:?}");
        }
    }

    #[test]
    fn store_create_read_overwrite_backup_prune_and_conflict() {
        let root = temp_root("fw-design-doc-store");
        let store = DesignDocStore::new(&root);

        // Missing doc reads cleanly with exists: false.
        let missing = store.get("alpha").unwrap();
        assert_eq!(missing.project_id, "alpha");
        assert!(!missing.exists);
        assert_eq!(missing.content, "");
        assert_eq!(missing.sha256, None);
        assert_eq!(missing.bytes, 0);
        assert_eq!(missing.updated_at_ms, None);

        // Creating with expected_sha256 fails closed with Conflict.
        let create_conflict = store.save("alpha", "# v1", Some(&"a".repeat(64)), 1000);
        assert!(matches!(
            create_conflict,
            Err(DesignDocError::Conflict {
                current_sha256: None
            })
        ));
        assert!(!store.doc_path("alpha").unwrap().exists());

        // Initial create succeeds without creating a backup.
        let created = store.save("alpha", "# v1\n", None, 1000).unwrap();
        assert!(!created.backup_created);
        assert!(created.design_doc.exists);
        assert_eq!(created.design_doc.content, "# v1\n");
        assert_eq!(created.design_doc.bytes, 5);
        assert_eq!(created.design_doc.updated_at_ms, Some(1000));
        let sha1 = created.design_doc.sha256.clone().unwrap();
        assert_eq!(sha1.len(), 64);

        let fetched = store.get("alpha").unwrap();
        assert!(fetched.exists);
        assert_eq!(fetched.content, "# v1\n");
        assert_eq!(fetched.sha256.as_deref(), Some(sha1.as_str()));
        assert_eq!(fetched.bytes, 5);
        assert!(fetched.updated_at_ms.is_some());

        // Mismatched expected_sha256 fails with Conflict and writes neither doc nor backup.
        let mismatch = store.save("alpha", "# bad", Some(&"0".repeat(64)), 2000);
        assert!(matches!(
            mismatch,
            Err(DesignDocError::Conflict {
                current_sha256: Some(ref cur)
            }) if cur == &sha1
        ));
        assert_eq!(store.get("alpha").unwrap().content, "# v1\n");
        assert!(fs::read_dir(store.backups_dir()).unwrap().next().is_none());

        // Separate project backup must not be pruned by alpha's overwrites.
        store.save("beta", "# beta 1", None, 1000).unwrap();
        store.save("beta", "# beta 2", None, 1100).unwrap();

        // Perform 12 overwrites on alpha (including duplicate timestamp collision handling)
        // and verify only the 10 newest alpha backups remain while beta's backup stays intact.
        let mut current_sha = sha1;
        for i in 2..=13 {
            let next_content = format!("# v{i}\n");
            let ts = if i <= 3 { 2000 } else { 2000 + i as i64 * 10 };
            let res = store
                .save("alpha", &next_content, Some(&current_sha), ts)
                .unwrap();
            assert!(res.backup_created);
            current_sha = res.design_doc.sha256.unwrap();
        }
        assert_eq!(store.get("alpha").unwrap().content, "# v13\n");

        let mut alpha_baks = Vec::new();
        let mut beta_baks = Vec::new();
        for entry in fs::read_dir(store.backups_dir()).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if name.starts_with("alpha.") {
                alpha_baks.push(name);
            } else if name.starts_with("beta.") {
                beta_baks.push(name);
            }
        }
        assert_eq!(alpha_baks.len(), MAX_BACKUPS_PER_PROJECT);
        assert_eq!(beta_baks.len(), 1);
        // Oldest alpha backup (# v1 at ts=2000) and # v2 (ts=2001) should have been pruned.
        assert!(!alpha_baks.iter().any(|n| n == "alpha.2000.md.bak"));
        assert!(!alpha_baks.iter().any(|n| n == "alpha.2001.md.bak"));
        assert!(alpha_baks.iter().any(|n| n == "alpha.2130.md.bak"));
        assert_eq!(
            fs::read_to_string(store.backups_dir().join("alpha.2130.md.bak")).unwrap(),
            "# v12\n"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn store_rejects_oversized_and_nul_content() {
        let root = temp_root("fw-design-doc-limits");
        let store = DesignDocStore::new(&root);

        let exact_max = "x".repeat(MAX_DESIGN_DOC_BYTES);
        assert!(store.save("maxdoc", &exact_max, None, 1000).is_ok());

        let too_big = "x".repeat(MAX_DESIGN_DOC_BYTES + 1);
        assert!(matches!(
            store.save("maxdoc", &too_big, None, 2000),
            Err(DesignDocError::ContentTooLarge { .. })
        ));
        assert!(matches!(
            store.save("maxdoc", "hello\0world", None, 2000),
            Err(DesignDocError::InvalidInput(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn store_fails_closed_on_reparse_redirects_and_corrupt_files() {
        // 1. Redirected state_dir fails closed on get and save without touching target.
        let redirect = RedirectFixture::new("fw-design-doc-reparse-root");
        let redirected_store = DesignDocStore::new(&redirect.link);
        assert!(matches!(
            redirected_store.get("proj"),
            Err(DesignDocError::Storage(_))
        ));
        assert!(matches!(
            redirected_store.save("proj", "# hi", None, 1000),
            Err(DesignDocError::Storage(_))
        ));
        assert!(fs::read_dir(&redirect.target).unwrap().next().is_none());
        drop(redirect);

        // 2. Redirected backups dir fails closed BEFORE overwriting existing doc.
        let root = temp_root("fw-design-doc-reparse-backups");
        let store = DesignDocStore::new(&root);
        store.save("proj", "# original", None, 1000).unwrap();
        let target = root.join("redirect-target");
        fs::create_dir(&target).unwrap();
        fs::remove_dir(store.backups_dir()).unwrap();
        create_dir_redirect(&store.backups_dir(), &target).unwrap();

        let err = store.save("proj", "# overwritten", None, 2000);
        assert!(matches!(err, Err(DesignDocError::Storage(_))));
        assert_eq!(store.get("proj").unwrap().content, "# original");
        assert!(fs::read_dir(&target).unwrap().next().is_none());

        remove_dir_redirect(&store.backups_dir());

        // 3. Redirected <project_id>.md fails closed on get and save.
        let doc_redirect = store.doc_path("badfile").unwrap();
        create_dir_redirect(&doc_redirect, &target).unwrap();
        assert!(matches!(
            store.get("badfile"),
            Err(DesignDocError::Storage(_))
        ));
        assert!(matches!(
            store.save("badfile", "# nope", None, 3000),
            Err(DesignDocError::Storage(_))
        ));
        remove_dir_redirect(&doc_redirect);

        // 4. Corrupt non-UTF-8 file fails closed on get.
        fs::write(store.doc_path("corrupt").unwrap(), [0xff, 0xfe, 0x00]).unwrap();
        assert!(matches!(
            store.get("corrupt"),
            Err(DesignDocError::Corrupt(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn http_auth_checked_before_method_and_body_and_enforces_status_codes() {
        let root = temp_root("fw-design-doc-http");
        let store = DesignDocStore::new(&root);
        let (s, p) = empty_snap();
        let snap = Snapshot {
            status: &s,
            providers: &p,
        };
        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");
        let bad_auth = "Bearer ffffffffffffffffffffffffffffffff";

        // Auth must fail closed (401) BEFORE method check, project_id check, or body cap.
        for (method, path, header, body) in [
            ("GET", "/v1/projects/demo/design-doc", None, ""),
            ("PUT", "/v1/projects/demo/design-doc", Some(bad_auth), "{}"),
            ("DELETE", "/v1/projects/../design-doc", None, ""),
            (
                "POST",
                "/v1/projects/demo/design-doc",
                Some(bad_auth),
                &"a".repeat(MAX_DESIGN_DOC_BODY_BYTES + 512),
            ),
        ] {
            let resp = route_with_design_docs(
                &req_bytes(method, path, header, body),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 401, "{method} {path}");
            assert_eq!(resp.header("www-authenticate"), Some("Bearer"));
            assert_eq!(parse_body(&resp)["error"]["code"], "unauthorized");
        }

        // Even with token: None, design-doc routes fail closed with 401.
        for method in ["GET", "PUT", "POST"] {
            let resp = route_with_design_docs(
                &req_bytes(method, "/v1/projects/demo/design-doc", None, r#"{"content":"x"}"#),
                &snap,
                Some(&store),
                None,
                Utc::now(),
            );
            assert_eq!(resp.status, 401, "no-token {method}");
        }

        // Unknown route paths return 404.
        for path in [
            "/v1/projects/demo",
            "/v1/projects//design-doc",
            "/v1/projects/demo/design-doc/",
            "/v1/projects/a/b/design-doc",
        ] {
            let resp = route_with_design_docs(
                &req_bytes("GET", path, Some(&auth), ""),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 404, "{path}");
        }

        // Disallowed methods return 405 with Allow header.
        for method in ["DELETE", "PATCH", "OPTIONS"] {
            let resp = route_with_design_docs(
                &req_bytes(method, "/v1/projects/demo/design-doc", Some(&auth), ""),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 405, "{method}");
            assert_eq!(resp.header("allow"), Some(DESIGN_DOC_ALLOW));
        }

        // Invalid / traversal project_id returns 400.
        for bad_id in ["..", "BadId", "-dash", "_under", "nul", "foo%2fbar", "a\\b"] {
            let path = format!("/v1/projects/{bad_id}/design-doc");
            let resp = route_with_design_docs(
                &req_bytes("GET", &path, Some(&auth), ""),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 400, "{path}");
        }

        // Query parameter rejected fail-closed.
        let query_resp = route_with_design_docs(
            &req_bytes("GET", "/v1/projects/demo/design-doc?x=1", Some(&auth), ""),
            &snap,
            Some(&store),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(query_resp.status, 400);

        // Unconfigured store returns 503.
        let unavail_resp = route_with_design_docs(
            &req_bytes("GET", "/v1/projects/demo/design-doc", Some(&auth), ""),
            &snap,
            None,
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(unavail_resp.status, 503);
        assert_eq!(
            parse_body(&unavail_resp)["error"]["code"],
            "design_docs_unavailable"
        );

        // Stale expected_sha256 returns 409 conflict via route_with_design_docs.
        let conflict_resp = route_with_design_docs(
            &req_bytes(
                "PUT",
                "/v1/projects/demo/design-doc",
                Some(&auth),
                &json!({"content": "v1", "expected_sha256": "0".repeat(64)}).to_string(),
            ),
            &snap,
            Some(&store),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(conflict_resp.status, 409);
        assert_eq!(parse_body(&conflict_resp)["error"]["code"], "conflict");

        // Strict JSON rejections: empty, syntax, duplicate key, unknown field, NUL byte.
        for bad_body in [
            "",
            "{",
            r#"{"content":"a","content":"b"}"#,
            r#"{"content":"a","extra":true}"#,
            r#"{"content":"a\u0000b"}"#,
        ] {
            let resp = route_with_design_docs(
                &req_bytes("PUT", "/v1/projects/demo/design-doc", Some(&auth), bad_body),
                &snap,
                Some(&store),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(resp.status, 400, "body={bad_body}");
        }

        // Oversized HTTP body (> 300 KiB) returns 413.
        let oversized_http = format!(r#"{{"content":"{}"}}"#, "x".repeat(MAX_DESIGN_DOC_BODY_BYTES));
        let resp_413_http = route_with_design_docs(
            &req_bytes("PUT", "/v1/projects/demo/design-doc", Some(&auth), &oversized_http),
            &snap,
            Some(&store),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_413_http.status, 413);

        // Valid JSON <= 300 KiB whose content > 256 KiB returns 413.
        let oversized_doc = format!(r#"{{"content":"{}"}}"#, "x".repeat(MAX_DESIGN_DOC_BYTES + 1));
        assert!(oversized_doc.len() <= MAX_DESIGN_DOC_BODY_BYTES);
        let resp_413_doc = route_with_design_docs(
            &req_bytes("POST", "/v1/projects/demo/design-doc", Some(&auth), &oversized_doc),
            &snap,
            Some(&store),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp_413_doc.status, 413);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_server_round_trip_backup_conflict_oversized_and_reparse() {
        let root = temp_root("fw-design-doc-loopback");
        let daemon_dir = root.join("daemon");
        let skill_dir = root.join("skill");
        fs::create_dir_all(&daemon_dir).unwrap();
        fs::create_dir_all(&skill_dir).unwrap();

        let tok = test_token();
        let auth = format!("Bearer {TEST_TOKEN}");
        let server = LoopbackServer::bind(0, Some(tok))
            .expect("bind loopback")
            .with_rw_options(daemon_dir.clone(), skill_dir);
        let addr = server.local_addr().expect("local addr");

        let exchange = |raw: Vec<u8>| -> (u16, String, Vec<u8>) {
            let client = thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).expect("connect");
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .expect("read timeout");
                stream.write_all(&raw).expect("write");
                stream.flush().expect("flush");
                let mut buf = Vec::new();
                stream.read_to_end(&mut buf).expect("read");
                buf
            });
            let (s, p) = empty_snap();
            let snap = Snapshot {
                status: &s,
                providers: &p,
            };
            let mut served = false;
            for _ in 0..400 {
                if server.serve_one(&snap).expect("serve_one") {
                    served = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            assert!(served, "server did not accept connection");
            let bytes = client.join().expect("client join");
            let text = String::from_utf8_lossy(&bytes);
            let (head, body) = text.split_once("\r\n\r\n").expect("HTTP response framing");
            let status_line = head.lines().next().expect("status line");
            let status: u16 = status_line
                .split_whitespace()
                .nth(1)
                .expect("status code")
                .parse()
                .expect("numeric status");
            (status, head.to_owned(), body.as_bytes().to_vec())
        };

        // 1. Initial GET -> 200 exists: false.
        let (status, _, body) = exchange(req_bytes(
            "GET",
            "/v1/projects/phoenix/design-doc",
            Some(&auth),
            "",
        ));
        assert_eq!(status, 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["design_doc"]["project_id"], "phoenix");
        assert_eq!(v["design_doc"]["exists"], false);
        assert!(v["design_doc"]["sha256"].is_null());

        // 2. PUT create -> 200 ok: true, backup_created: false.
        let (status, _, body) = exchange(req_bytes(
            "PUT",
            "/v1/projects/phoenix/design-doc",
            Some(&auth),
            r##"{"content":"# Phoenix\nInitial spec."}"##,
        ));
        assert_eq!(status, 200);
        let created: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(created["schema_version"], 1);
        assert_eq!(created["ok"], true);
        assert_eq!(created["backup_created"], false);
        assert_eq!(created["design_doc"]["exists"], true);
        let sha1 = created["design_doc"]["sha256"].as_str().unwrap().to_owned();

        // 3. GET and HEAD match Content-Length, HEAD has empty body.
        let (get_status, _, get_body) = exchange(req_bytes(
            "GET",
            "/v1/projects/phoenix/design-doc",
            Some(&auth),
            "",
        ));
        assert_eq!(get_status, 200);
        let (head_status, head_hdrs, head_body) = exchange(req_bytes(
            "HEAD",
            "/v1/projects/phoenix/design-doc",
            Some(&auth),
            "",
        ));
        assert_eq!(head_status, 200);
        assert!(head_body.is_empty());
        assert!(head_hdrs.contains(&format!("Content-Length: {}", get_body.len())));

        // 4. POST overwrite with expected_sha256 -> 200 backup_created: true + backup on disk.
        let update_payload = json!({
            "content": "# Phoenix\nUpdated spec.",
            "expected_sha256": sha1,
        })
        .to_string();
        let (status, _, body) = exchange(req_bytes(
            "POST",
            "/v1/projects/phoenix/design-doc",
            Some(&auth),
            &update_payload,
        ));
        assert_eq!(status, 200);
        let updated: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(updated["ok"], true);
        assert_eq!(updated["backup_created"], true);
        assert_eq!(
            updated["design_doc"]["content"],
            "# Phoenix\nUpdated spec."
        );
        let backups_dir = daemon_dir.join("design-docs").join("backups");
        let backups: Vec<_> = fs::read_dir(&backups_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            fs::read_to_string(&backups[0]).unwrap(),
            "# Phoenix\nInitial spec."
        );

        // 5. PUT with stale sha1 -> 409 Conflict, content preserved.
        let stale_payload = json!({
            "content": "# Stale overwrite",
            "expected_sha256": sha1,
        })
        .to_string();
        let (status, _, _) = exchange(req_bytes(
            "PUT",
            "/v1/projects/phoenix/design-doc",
            Some(&auth),
            &stale_payload,
        ));
        assert_eq!(status, 409);
        assert_eq!(
            fs::read_to_string(daemon_dir.join("design-docs").join("phoenix.md")).unwrap(),
            "# Phoenix\nUpdated spec."
        );

        // 6. Oversized body (> 300 KiB) -> 413 rejected from head before reading body.
        let huge_headers = format!(
            "PUT /v1/projects/phoenix/design-doc HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Length: {}\r\n\r\n",
            MAX_DESIGN_DOC_BODY_BYTES + 1
        );
        let (status, _, _) = exchange(huge_headers.into_bytes());
        assert_eq!(status, 413);

        // 7. Reparse/junction planted at design-docs/backups -> 503 fail-closed, doc untouched.
        let target = root.join("redirect-target");
        fs::create_dir(&target).unwrap();
        fs::remove_dir_all(&backups_dir).unwrap();
        create_dir_redirect(&backups_dir, &target).unwrap();
        let (status, _, _) = exchange(req_bytes(
            "PUT",
            "/v1/projects/phoenix/design-doc",
            Some(&auth),
            r##"{"content":"# Should fail closed"}"##,
        ));
        assert_eq!(status, 503);
        assert_eq!(
            fs::read_to_string(daemon_dir.join("design-docs").join("phoenix.md")).unwrap(),
            "# Phoenix\nUpdated spec."
        );
        remove_dir_redirect(&backups_dir);

        let _ = fs::remove_dir_all(&root);
    }
}
