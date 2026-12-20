//! Bounded read-only workspace inspection routes (`/v1/workspace/*`).
//!
//! Native workspace tree, file and Git endpoints:
//! - Explicit allowlisted workspace root map (`WorkspaceRoots`), fail-closed on unknown roots.
//! - Rejects symlinks and Windows reparse points/junctions (`verify_dir_no_reparse`,
//!   `verify_file_no_reparse`, `is_reparse_or_symlink`, TOCTOU-safe `storage::open_local_file`),
//!   `..` traversal, absolute paths, NUL bytes, drive letters, Windows device names,
//!   blocked directories (`.git`, `node_modules`, `target`, `.venv`, `__pycache__`, plus any
//!   caller-configured protected directory names), and secret-like filenames (`.env*`,
//!   `local-api.json`, `config.json`, `.git`, `*.pem`, `*.key`, `*.jks`, `*.keystore`, `*secret*`,
//!   `*token*`, `*credentials*`, `id_rsa*`, `id_ed25519*`).
//! - Bounded directory listings (`MAX_WORKSPACE_TREE_ENTRIES = 500`), bounded file reads
//!   (`MAX_WORKSPACE_FILE_BYTES = 128 KiB`), binary detection, and secret redaction via
//!   [`crate::harness_api::redact_text`] (backed by `fw_core::secrets`).
//! - Bounded, shell-free Git status and history, filtered by workspace path rules.
#![forbid(unsafe_code)]

mod git_metadata;

use crate::{
    harness_api::redact_text,
    html_render_safety::{MIME_PDF, MIME_SQLITE, MIME_SVG, MIME_ZIP, file_header_mime_type},
    http::{Head, Response, SCHEMA_VERSION, error, json_response},
    storage::{is_reparse_or_symlink, open_local_file, verify_dir_no_reparse, verify_file_no_reparse},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Canonical versioned workspace tree route (`GET/HEAD`).
pub const WORKSPACE_TREE_PATH: &str = "/v1/workspace/tree";
/// Canonical versioned workspace file route (`GET/HEAD`).
pub const WORKSPACE_FILE_PATH: &str = "/v1/workspace/file";
/// Canonical versioned workspace git status route (`GET/HEAD`).
pub const WORKSPACE_GIT_PATH: &str = "/v1/workspace/git";

/// Maximum directory entries returned by `/v1/workspace/tree`.
pub const MAX_WORKSPACE_TREE_ENTRIES: usize = 500;
/// Backwards-compatible alias for [`MAX_WORKSPACE_TREE_ENTRIES`].
pub const MAX_TREE_ENTRIES: usize = MAX_WORKSPACE_TREE_ENTRIES;
/// Maximum file bytes read by `/v1/workspace/file` (128 KiB).
pub const MAX_WORKSPACE_FILE_BYTES: usize = 128 * 1024;
/// Backwards-compatible alias for [`MAX_WORKSPACE_FILE_BYTES`].
pub const MAX_FILE_BYTES: usize = MAX_WORKSPACE_FILE_BYTES;

const MAX_REL_PATH_LEN: usize = 512;
const MAX_BRANCH_LEN: usize = 80;
const MAX_GIT_STATUS_ENTRIES: usize = 200;
const MAX_GIT_LOG_ENTRIES: usize = 10;
const MAX_GIT_OUTPUT_BYTES: usize = 64 * 1024;
const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_POLL_INTERVAL: Duration = Duration::from_millis(15);
const GIT_PIPE_JOIN_GRACE: Duration = Duration::from_millis(200);
const GIT_READ_CHUNK_BYTES: usize = 4 * 1024;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) const BLOCKED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    "dist",
    "build",
    ".next",
];

const WINDOWS_RESERVED_DEVICES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Allowlisted named workspace roots exposed to read-only inspection routes.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceRoots {
    roots: BTreeMap<String, PathBuf>,
    protected_dirs: BTreeSet<String>,
}

impl WorkspaceRoots {
    pub(crate) fn project_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.roots.values()
    }

    /// Construct an empty workspace root registry (fail-closed).
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when no allowlisted workspace roots are registered.
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Load allowlisted workspace roots from a parsed `<skill_dir>/config.json`.
    ///
    /// Supports:
    /// - `"workspace_roots": { "name": "/path/to/dir", ... }`
    /// - `"workspace_roots": [ "/path/to/dir", ... ]`
    /// - Optional `"workspace_protected_dirs": [ "PrivateDir", ... ]`
    ///
    /// When `"workspace_roots"` is omitted/null, falls back to `default_repo_root` (if
    /// provided and valid) or `skill_dir` (if valid and non-redirected). When
    /// `"workspace_roots"` is explicitly present as an empty object/array, stays fail-closed.
    pub fn from_config(
        config: &Value,
        skill_dir: &Path,
        default_repo_root: Option<&Path>,
    ) -> Self {
        let mut out = Self::new();
        if let Some(protected) = config
            .get("workspace_protected_dirs")
            .and_then(Value::as_array)
        {
            for item in protected {
                if let Some(name) = item.as_str() {
                    out.add_protected_dir(name);
                }
            }
        }

        match config.get("workspace_roots") {
            Some(Value::Object(map)) => {
                for (name, val) in map {
                    if let Some(raw_path) = val.as_str() {
                        out.insert_validated(name, resolve_config_path(skill_dir, raw_path));
                    }
                }
                out
            }
            Some(Value::Array(items)) => {
                for val in items {
                    if let Some(raw_path) = val.as_str() {
                        let path = resolve_config_path(skill_dir, raw_path);
                        let name = default_root_name(&path, "workspace");
                        out.insert_validated(name, path);
                    }
                }
                out
            }
            Some(Value::Null) | None => {
                if let Some(repo_root) = default_repo_root {
                    let resolved = resolve_path_against(skill_dir, repo_root);
                    let name = default_root_name(&resolved, "repo");
                    out.insert_validated(name, resolved);
                } else {
                    let name = default_root_name(skill_dir, "workspace");
                    out.insert_validated(name, skill_dir.to_path_buf());
                }
                out
            }
            // Malformed non-object/non-array config: fail closed.
            Some(_) => out,
        }
    }

    fn insert_validated(&mut self, name: impl Into<String>, path: PathBuf) {
        if verify_dir_no_reparse(&path).is_err() {
            return;
        }
        if !path.is_dir() {
            return;
        }
        self.insert(name, path);
    }

    /// Add an additional case-insensitive directory name to block from tree/file inspection.
    pub fn add_protected_dir(&mut self, name: impl Into<String>) {
        let low = name.into().trim().to_ascii_lowercase();
        if !low.is_empty() {
            self.protected_dirs.insert(low);
        }
    }

    /// Register a named root directory. Rejects blocked directory names.
    pub fn insert(&mut self, name: impl Into<String>, path: PathBuf) {
        let key = name.into().trim().to_string();
        if key.is_empty() || self.is_blocked_segment(&key) {
            return;
        }
        self.roots.insert(key, path);
    }

    pub(crate) fn is_blocked_segment(&self, name: &str) -> bool {
        let low = name.to_ascii_lowercase();
        BLOCKED_DIRS.iter().any(|b| *b == low) || self.protected_dirs.contains(&low)
    }

    pub(crate) fn permits_project(&self, name: &str, policy: &fw_core::file_policy::FilePolicy) -> bool {
        !name.trim().is_empty()
            && resolve_safe_path(self, name, "").is_ok_and(|(_, path, _)| {
                path.is_dir() && crate::file_policy::visible_path(&path, policy)
            })
    }

    /// Sorted list of configured root names.
    pub fn names(&self) -> Vec<String> {
        self.roots.keys().cloned().collect()
    }

    /// Resolve a requested root name (defaulting to the first configured root when empty).
    pub(crate) fn resolve_root(&self, raw_root: &str) -> Option<(&str, &Path)> {
        let trimmed = raw_root.trim();
        if trimmed.is_empty() {
            self.roots.iter().next().map(|(k, v)| (k.as_str(), v.as_path()))
        } else {
            self.roots
                .get_key_value(trimmed)
                .map(|(k, v)| (k.as_str(), v.as_path()))
        }
    }
}

fn resolve_path_against(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn resolve_config_path(base: &Path, raw: &str) -> PathBuf {
    resolve_path_against(base, Path::new(raw.trim()))
}

fn default_root_name(path: &Path, fallback: &str) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

#[derive(Debug, Clone, Serialize)]
struct TreeEntry {
    name: String,
    path: String,
    #[serde(rename = "type")]
    kind: &'static str,
    size: Option<u64>,
}

pub(crate) fn is_windows_device_name(seg: &str) -> bool {
    let trimmed = seg.trim_end_matches(['.', ' ']);
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let low = stem.to_ascii_lowercase();
    WINDOWS_RESERVED_DEVICES.iter().any(|d| *d == low)
}

pub(crate) fn is_blocked_file(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    if low == ".env"
        || low.starts_with(".env.")
        || low.ends_with(".env")
        || low == ".git"
        || low == "local-api.json"
        || low == "local-api.staging.json"
        || low == "config.json"
        || low == ".npmrc"
        || low == ".netrc"
        || low == ".pypirc"
        || low == ".htpasswd"
    {
        return true;
    }
    for ext in [
        ".pem", ".key", ".p8", ".p12", ".pfx", ".jks", ".keystore", ".seed", ".der", ".kdbx",
    ] {
        if low.ends_with(ext) {
            return true;
        }
    }
    for needle in [
        "secret",
        "token",
        "credential",
        "private_key",
        "id_rsa",
        "id_ed25519",
        "id_dsa",
        "id_ecdsa",
    ] {
        if low.contains(needle) {
            return true;
        }
    }
    false
}

pub(crate) fn percent_decode(raw: &str) -> Result<String, &'static str> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err("invalid_query_encoding");
                }
                let hi = hex_val(bytes[i + 1]).ok_or("invalid_query_encoding")?;
                let lo = hex_val(bytes[i + 2]).ok_or("invalid_query_encoding")?;
                let b = (hi << 4) | lo;
                if b == 0 {
                    return Err("invalid_path");
                }
                out.push(b);
                i += 3;
            }
            0 => return Err("invalid_path"),
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "invalid_query_encoding")
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_query_params(query: Option<&str>) -> Result<(String, String), &'static str> {
    let mut root = String::new();
    let mut path = String::new();
    let mut seen_root = false;
    let mut seen_path = false;
    let Some(q) = query else {
        return Ok((root, path));
    };
    if q.is_empty() {
        return Ok((root, path));
    }
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded = percent_decode(v)?;
        match k {
            "root" => {
                if seen_root {
                    return Err("duplicate_query_param");
                }
                seen_root = true;
                root = decoded;
            }
            "path" => {
                if seen_path {
                    return Err("duplicate_query_param");
                }
                seen_path = true;
                path = decoded;
            }
            _ => return Err("unknown_query_param"),
        }
    }
    Ok((root, path))
}

fn resolve_safe_path(
    roots: &WorkspaceRoots,
    raw_root: &str,
    raw_rel: &str,
) -> Result<(String, PathBuf, String), (u16, &'static str)> {
    let (rname, root_dir) = roots
        .resolve_root(raw_root)
        .ok_or((404, "unknown_workspace_root"))?;
    if verify_dir_no_reparse(root_dir).is_err() {
        return Err((403, "symlink_blocked"));
    }
    let canonical_root = fs::canonicalize(root_dir).map_err(|_| (404, "workspace_root_missing"))?;
    let trimmed_raw = raw_rel.trim();
    if trimmed_raw.len() > MAX_REL_PATH_LEN {
        return Err((400, "path_too_long"));
    }
    if trimmed_raw.contains('\0')
        || trimmed_raw.starts_with('/')
        || trimmed_raw.starts_with('\\')
        || trimmed_raw.contains(':')
    {
        return Err((403, "blocked_path"));
    }
    let trimmed = trimmed_raw.replace('\\', "/");

    let mut current = canonical_root.clone();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".."
            || seg.ends_with('.')
            || seg.ends_with(' ')
            || roots.is_blocked_segment(seg)
            || is_windows_device_name(seg)
        {
            return Err((403, "blocked_path"));
        }
        let p = Path::new(seg);
        let mut comps = p.components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => {}
            _ => return Err((403, "blocked_path")),
        }
        current.push(seg);
        let meta = fs::symlink_metadata(&current).map_err(|_| (404, "not_found"))?;
        if is_reparse_or_symlink(&meta) {
            return Err((403, "symlink_blocked"));
        }
    }

    let canonical_target = fs::canonicalize(&current).map_err(|_| (404, "not_found"))?;
    let Ok(canonical_rel) = canonical_target.strip_prefix(&canonical_root) else {
        return Err((403, "path_escapes_root"));
    };
    let mut canonical_parts: Vec<String> = Vec::new();
    for comp in canonical_rel.components() {
        match comp {
            Component::Normal(os_seg) => {
                let Some(seg) = os_seg.to_str() else {
                    return Err((403, "blocked_path"));
                };
                if seg.ends_with('.')
                    || seg.ends_with(' ')
                    || roots.is_blocked_segment(seg)
                    || is_windows_device_name(seg)
                {
                    return Err((403, "blocked_path"));
                }
                canonical_parts.push(seg.to_string());
            }
            _ => return Err((403, "path_escapes_root")),
        }
    }
    Ok((rname.to_string(), canonical_target, canonical_parts.join("/")))
}

pub(crate) fn respond_tree(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    policy_dir: Option<&Path>,
) -> Response {
    let Some(roots) = roots else {
        return error(503, "workspace_unavailable");
    };
    let (raw_root, raw_rel) = match parse_query_params(head.query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    let visible_roots = || {
        let mut names = roots.names();
        if crate::file_policy::active(&policy) {
            names.retain(|name| roots.permits_project(name, &policy));
        }
        names
    };
    let (rname, target, clean_rel) = match resolve_safe_path(roots, &raw_root, &raw_rel) {
        Ok(v) => v,
        Err((status, code)) => {
            return json_response(
                status,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": false,
                    "error": code,
                    "roots": visible_roots(),
                }),
            );
        }
    };
    if !crate::file_policy::visible_path(&target, &policy) {
        return error(403, "file_policy_blocked");
    }
    if !target.is_dir() {
        return json_response(
            404,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "error": "not_a_directory",
                "roots": visible_roots(),
            }),
        );
    }
    if verify_dir_no_reparse(&target).is_err() {
        return json_response(
            403,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "error": "symlink_blocked",
                "roots": visible_roots(),
            }),
        );
    }

    let read_dir = match fs::read_dir(&target) {
        Ok(it) => it,
        Err(_) => {
            return json_response(
                403,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": false,
                    "error": "unreadable_directory",
                    "roots": visible_roots(),
                }),
            );
        }
    };

    let mut entries: Vec<TreeEntry> = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if is_windows_device_name(&name) || roots.is_blocked_segment(&name) {
            continue;
        }
        if !crate::file_policy::visible_path(&item.path(), &policy) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(item.path()) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let is_dir = meta.is_dir();
        if !is_dir && is_blocked_file(&name) {
            continue;
        }
        let rel = if clean_rel.is_empty() {
            name.clone()
        } else {
            format!("{clean_rel}/{name}")
        };
        entries.push(TreeEntry {
            name,
            path: rel,
            kind: if is_dir { "dir" } else { "file" },
            size: if is_dir { None } else { Some(meta.len()) },
        });
    }

    entries.sort_by(|a, b| {
        let ord_a = if a.kind == "dir" { 0u8 } else { 1u8 };
        let ord_b = if b.kind == "dir" { 0u8 } else { 1u8 };
        ord_a
            .cmp(&ord_b)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    let truncated = entries.len() > MAX_WORKSPACE_TREE_ENTRIES;
    if truncated {
        entries.truncate(MAX_WORKSPACE_TREE_ENTRIES);
    }

    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "root": rname,
            "roots": visible_roots(),
            "path": clean_rel,
            "entries": entries,
            "truncated": truncated,
        }),
    )
}

// Resolve chat links before using the normal workspace reader and redaction.
fn chat_document(roots: &WorkspaceRoots, raw: &str) -> Option<(WorkspaceRoots, String, String)> {
    let path = Path::new(raw);
    crate::storage::verify_local_path(path, false).ok()?;
    let mut scoped = roots.clone();
    if let Some(dir) = std::env::home_dir().map(|h| h.join(".fleet-watch"))
        && path == dir.join("ARCHITECTURE_MAP.md")
    {
        scoped.insert("orbis-map", dir);
        return Some((scoped, "orbis-map".into(), "ARCHITECTURE_MAP.md".into()));
    }
    let (name, rel) = roots.roots.iter().find_map(|(name, base)| {
        base.parent()?;
        Some((name.clone(), path.strip_prefix(base).ok()?))
    })?;
    if rel.iter().any(|part| part.to_str().is_none_or(|s| s.starts_with('.') || s.contains(':'))) {
        return None;
    }
    Some((scoped, name, rel.to_str()?.to_owned()))
}

pub(crate) fn respond_file(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    policy_dir: Option<&Path>,
) -> Response {
    let Some(roots) = roots.filter(|registry| !registry.is_empty()) else {
        return error(503, "workspace_unavailable");
    };
    let (raw_root, raw_rel) = match parse_query_params(head.query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let scoped;
    let (roots, raw_root, raw_rel) = if raw_root.is_empty() && Path::new(&raw_rel).is_absolute() {
        let Some((registry, name, rel)) = chat_document(roots, &raw_rel) else {
            return error(403, "blocked_path");
        };
        scoped = registry;
        (&scoped, name, rel)
    } else {
        (roots, raw_root, raw_rel)
    };
    let (rname, target, clean_rel) = match resolve_safe_path(roots, &raw_root, &raw_rel) {
        Ok(v) => v,
        Err((status, code)) => return error(status, code),
    };
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    if !crate::file_policy::visible_path(&target, &policy) {
        return error(403, "file_policy_blocked");
    }
    if clean_rel.is_empty() {
        return error(400, "missing_file_path");
    }
    let Some(fname) = target.file_name().and_then(|n| n.to_str()) else {
        return error(403, "blocked_file");
    };
    if is_blocked_file(fname) || roots.is_blocked_segment(fname) {
        return error(403, "blocked_file");
    }
    let Ok(pre_meta) = fs::symlink_metadata(&target) else {
        return error(404, "not_a_file");
    };
    if is_reparse_or_symlink(&pre_meta) {
        return error(403, "symlink_blocked");
    }
    if !pre_meta.is_file() {
        return error(404, "not_a_file");
    }
    if verify_file_no_reparse(&target).is_err() {
        return error(403, "symlink_blocked");
    }
    let Ok(file) = open_local_file(&target) else {
        return error(403, "unreadable_file");
    };
    let Ok(meta) = file.metadata() else {
        return error(403, "unreadable_file");
    };
    let mut raw = Vec::new();
    if file
        .take((MAX_WORKSPACE_FILE_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .is_err()
    {
        return error(403, "unreadable_file");
    }
    let truncated = raw.len() > MAX_WORKSPACE_FILE_BYTES;
    let slice = &raw[..raw.len().min(MAX_WORKSPACE_FILE_BYTES)];
    let size = meta.len();
    let mime = file_header_mime_type(slice);
    let binary = slice.contains(&0)
        || mime.is_some_and(|m| {
            matches!(m, MIME_PDF | MIME_SQLITE | MIME_ZIP)
                || (m.starts_with("image/") && m != MIME_SVG)
        });
    if binary {
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "root": rname,
                "path": clean_rel,
                "size": size,
                "size_bytes": size,
                "binary": true,
                "mime": mime,
                "truncated": false,
                "content": "",
            }),
        );
    }
    let text = redact_text(&String::from_utf8_lossy(slice));
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "root": rname,
            "path": clean_rel,
            "size": size,
            "size_bytes": size,
            "binary": false,
            "mime": mime,
            "truncated": truncated,
            "content": text,
        }),
    )
}

fn build_readonly_git_command(root_dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear();

    #[cfg(windows)]
    const SAFE_ENV_KEYS: &[&str] = &["PATH", "PATHEXT", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"];
    #[cfg(not(windows))]
    const SAFE_ENV_KEYS: &[&str] = &["PATH", "TMPDIR"];

    for key in SAFE_ENV_KEYS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    #[cfg(not(windows))]
    if std::env::var_os("PATH").is_none() {
        cmd.env("PATH", "/usr/bin:/bin");
    }

    #[cfg(windows)]
    let null_device = "NUL";
    #[cfg(not(windows))]
    let null_device = "/dev/null";

    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_device)
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C")
        .arg("-c")
        .arg(format!("core.hooksPath={null_device}"))
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("gc.auto=0")
        .arg("-c")
        .arg("maintenance.auto=false")
        .arg("--no-optional-locks")
        .args(args)
        .current_dir(root_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut truncated = false;
    let mut buf = Vec::new();
    let mut chunk = [0u8; GIT_READ_CHUNK_BYTES];
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Ok((buf, truncated));
        }
        let take = n.min(max_bytes - buf.len());
        buf.extend_from_slice(&chunk[..take]);
        // Drain through EOF, even if the cap lands exactly between records.
        truncated |= take < n;
    }
}

pub(crate) fn run_git_bounded(root_dir: &Path, args: &[&str]) -> Option<(String, bool)> {
    let mut cmd = build_readonly_git_command(root_dir, args);
    let mut child = fw_meters::ChildGuard::spawn_in_tree(&mut cmd).ok()?;
    let stdout_pipe = child.child_mut().stdout.take()?;
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let out = read_bounded(stdout_pipe, MAX_GIT_OUTPUT_BYTES);
        let _ = tx.send(out);
    });

    let deadline = Instant::now() + GIT_COMMAND_TIMEOUT;
    let status = loop {
        match child.try_wait_exited() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    child.terminate_tree();
                    return None;
                }
                thread::sleep(GIT_POLL_INTERVAL);
            }
            Err(_) => {
                child.terminate_tree();
                return None;
            }
        }
    };
    // Descendants may still own the output pipe after Git exits.
    child.terminate_tree();
    if !status.success() {
        return None;
    }
    let (bytes, truncated) = rx.recv_timeout(GIT_PIPE_JOIN_GRACE).ok()?.ok()?;
    Some((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

pub(crate) fn respond_git(
    head: &Head<'_>,
    roots: Option<&WorkspaceRoots>,
    policy_dir: Option<&Path>,
) -> Response {
    let Some(roots) = roots else {
        return error(503, "workspace_unavailable");
    };
    let (raw_root, raw_rel) = match parse_query_params(head.query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    if !raw_rel.is_empty() {
        return error(400, "unexpected_path_param");
    }
    let Some((rname, root_dir)) = roots.resolve_root(&raw_root) else {
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "root": raw_root,
                "branch": null,
                "dirty": null,
                "ahead": null,
                "behind": null,
                "status": [],
                "log": [],
            }),
        );
    };
    // Git scans the full tree and can disclose denied names in status output.
    let Ok(policy) = crate::file_policy::load(policy_dir) else {
        return error(403, "file_policy_blocked");
    };
    if crate::file_policy::active(&policy) {
        return error(403, "file_policy_blocked");
    }
    if verify_dir_no_reparse(root_dir).is_err() {
        return error(403, "symlink_blocked");
    }

    let Some((status_stdout, truncated)) = run_git_bounded(
        root_dir,
        &["status", "--porcelain=v1", "-z", "--branch", "--untracked-files=all"],
    ) else {
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": false,
                "root": rname,
                "branch": null,
                "dirty": null,
                "ahead": null,
                "behind": null,
                "status": [],
                "log": [],
            }),
        );
    };

    let header = status_stdout.split_once('\0');
    let mut branch: Option<String> = None;
    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    let mut dirty: u32 = 0;
    let mut status_lines: Vec<String> = Vec::new();

    if let Some((first, body)) = header
        && let Some(hdr) = first.strip_prefix("## ")
    {
        let raw_branch = hdr.split("...").next().unwrap_or(hdr).trim();
        let cleaned = raw_branch
            .strip_prefix("No commits yet on ")
            .unwrap_or(raw_branch);
        if git_metadata::visible_path(roots, cleaned) {
            branch = Some(cleaned.chars().take(MAX_BRANCH_LEN).collect());
        }
        ahead = parse_bracket_count(hdr, "ahead ");
        behind = parse_bracket_count(hdr, "behind ");
        (dirty, status_lines) = git_metadata::status(roots, body);
    }

    let log_limit = MAX_GIT_LOG_ENTRIES.to_string();
    let log_lines = run_git_bounded(root_dir, &[
        "log", "--root", "-n", &log_limit, "-z", "--format=%x00%h %s", "--name-only",
        "--no-renames", "--no-notes", "--no-show-signature", "--diff-merges=first-parent",
    ])
    .map(|(out, _)| git_metadata::log(roots, &out))
    .unwrap_or_default();

    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "root": rname,
            "branch": branch,
            "dirty": (!truncated).then_some(dirty),
            "ahead": ahead,
            "behind": behind,
            "status": status_lines,
            "log": log_lines,
        }),
    )
}

fn parse_bracket_count(hdr: &str, needle: &str) -> u32 {
    let Some(idx) = hdr.find(needle) else {
        return 0;
    };
    let rest = &hdr[idx + needle.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{
            BearerToken, Snapshot, route_with_workspace_roots,
            route_with_workspace_roots_and_web_host,
        },
        web_host_routes::WebHostConfig,
    };
    use chrono::Utc;
    use serde_json::Value;

    fn make_temp_dir(tag: &str) -> PathBuf {
        crate::storage::tests::temp_root(&format!("fw-ws-{tag}"))
    }

    fn get_req(path: &str, token: Option<&str>) -> Vec<u8> {
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n").into_bytes()
    }

    fn get_req_cookie(path: &str, cookie_token: &str) -> Vec<u8> {
        format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: fw_session={cookie_token}\r\n\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn tree_and_file_block_secrets_traversal_and_protected_dirs() {
        let dir = make_temp_dir("guard");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("PrivateVault")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join("src/app.rs"),
            "pub fn hi() { /* sk-ant-secretvalue1234567890 */ }\n",
        )
        .unwrap();
        fs::write(dir.join(".env"), "API_KEY=secret").unwrap();
        fs::write(dir.join("local-api.json"), "{\"token\":\"abc\"}").unwrap();
        fs::write(dir.join("config.json"), "{\"daemon_http\":{\"enabled\":true}}").unwrap();
        fs::write(dir.join("tls.pem"), "-----BEGIN PRIVATE KEY-----").unwrap();
        fs::write(dir.join("signing.key"), "secret-key").unwrap();
        fs::write(dir.join("id_rsa"), "ssh-private-key").unwrap();
        fs::write(dir.join(".git/config"), "[core]\n").unwrap();
        fs::write(dir.join("PrivateVault/private.txt"), "nope").unwrap();

        let mut roots = WorkspaceRoots::new();
        roots.add_protected_dir("privatevault");
        roots.insert("demo", dir.clone());
        let link = |file: &str| chat_document(&roots, dir.join(file).to_str().unwrap());
        assert!(link("src/app.rs").is_some());
        assert!(link(".codex/session.md").is_none());
        assert!(link("../outside.md").is_none());
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();

        for (file, expected) in [("src/app.rs", 200), (".env", 403), ("PrivateVault/private.txt", 403), ("config.json", 403)] {
            let path = dir.join(file).display().to_string().replace('\\', "/").replace(' ', "%20");
            let request = get_req(&format!("/v1/workspace/file?path={path}"), Some(tok_str));
            let response = route_with_workspace_roots(&request, &snap, Some(&roots), Some(&tok), Utc::now());
            assert_eq!(response.status, expected, "{file}");
            assert!(!String::from_utf8_lossy(&response.body).contains("sk-ant-secretvalue"));
        }

        // Unauthenticated rejected on all three routes
        for route_path in [
            WORKSPACE_TREE_PATH,
            WORKSPACE_FILE_PATH,
            WORKSPACE_GIT_PATH,
        ] {
            let unauth = route_with_workspace_roots(
                &get_req(route_path, None),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(unauth.status, 401, "expected 401 for {route_path}");
        }

        // Tree omits .env, local-api.json, tls.pem, signing.key, id_rsa, .git, and PrivateVault
        let tree = route_with_workspace_roots(
            &get_req("/v1/workspace/tree?root=demo", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(tree.status, 200);
        let tv: Value = serde_json::from_slice(&tree.body).unwrap();
        assert_eq!(tv["ok"], true);
        assert_eq!(tv["root"], "demo");
        let names: Vec<&str> = tv["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["src"]);

        // File read works via the workspace route, exposes size + size_bytes, and redacts secrets
        let file = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=src/app.rs", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(file.status, 200);
        let fv: Value = serde_json::from_slice(&file.body).unwrap();
        assert_eq!(fv["ok"], true);
        assert_eq!(fv["binary"], false);
        assert_eq!(fv["truncated"], false);
        assert_eq!(fv["size"], fv["size_bytes"]);
        assert!(
            !fv["content"]
                .as_str()
                .unwrap()
                .contains("sk-ant-secretvalue1234567890")
        );

        // Traversal, absolute paths, Windows device paths, null bytes, secret files, and PrivateVault blocked
        for blocked in [
            "/v1/workspace/file?root=demo&path=../secret.txt",
            "/v1/workspace/file?root=demo&path=src/../../secret.txt",
            "/v1/workspace/file?root=demo&path=/etc/passwd",
            "/v1/workspace/file?root=demo&path=C:/Windows/win.ini",
            "/v1/workspace/file?root=demo&path=%5C%5C%3F%5CC:/Windows/win.ini",
            "/v1/workspace/file?root=demo&path=NUL",
            "/v1/workspace/file?root=demo&path=CON.txt",
            "/v1/workspace/file?root=demo&path=.env",
            "/v1/workspace/file?root=demo&path=local-api.json",
            "/v1/workspace/file?root=demo&path=config.json",
            "/v1/workspace/file?root=demo&path=tls.pem",
            "/v1/workspace/file?root=demo&path=signing.key",
            "/v1/workspace/file?root=demo&path=id_rsa",
            "/v1/workspace/file?root=demo&path=.git/config",
            "/v1/workspace/tree?root=demo&path=.git.",
            "/v1/workspace/file?root=demo&path=.git./config",
            "/v1/workspace/file?root=demo&path=.git%20/config",
            "/v1/workspace/tree?root=demo&path=PrivateVault",
            "/v1/workspace/tree?root=demo&path=PrivateVault.",
            "/v1/workspace/file?root=demo&path=PrivateVault./private.txt",
            "/v1/workspace/tree?root=demo&path=PrivateVault%20",
            "/v1/workspace/file?root=demo&path=PrivateVault%20/private.txt",
        ] {
            let r = route_with_workspace_roots(
                &get_req(blocked, Some(tok_str)),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(r.status, 403, "expected 403 for {blocked}");
        }

        // Encoded NUL byte rejected with 400 invalid_path
        let nul_req = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=src/app.rs%00.txt", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(nul_req.status, 400);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_preview_truncates_large_files_and_flags_binary() {
        let dir = make_temp_dir("trunc-bin");
        let big = "a".repeat(MAX_WORKSPACE_FILE_BYTES + 1024);
        fs::write(dir.join("big.txt"), &big).unwrap();
        fs::write(dir.join("bin.dat"), b"\x89PNG\r\n\x1a\n").unwrap();
        fs::write(dir.join("spoof.png"), b"ordinary text").unwrap();

        let mut roots = WorkspaceRoots::new();
        roots.insert("demo", dir.clone());
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();

        let r_big = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=big.txt", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(r_big.status, 200);
        let vb: Value = serde_json::from_slice(&r_big.body).unwrap();
        assert_eq!(vb["ok"], true);
        assert_eq!(vb["truncated"], true);
        assert_eq!(vb["binary"], false);
        assert_eq!(vb["content"].as_str().unwrap().len(), MAX_WORKSPACE_FILE_BYTES);
        assert_eq!(
            vb["size"].as_u64().unwrap() as usize,
            MAX_WORKSPACE_FILE_BYTES + 1024
        );

        let r_bin = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=bin.dat", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(r_bin.status, 200);
        let vbin: Value = serde_json::from_slice(&r_bin.body).unwrap();
        assert_eq!(vbin["ok"], true);
        assert_eq!(vbin["binary"], true);
        assert_eq!(vbin["mime"], "image/png");
        assert_eq!(vbin["content"], "");

        let spoof = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=spoof.png", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(spoof.status, 200);
        let body: Value = serde_json::from_slice(&spoof.body).unwrap();
        assert_eq!(body["binary"], false);
        assert_eq!(body["mime"], Value::Null);
        assert_eq!(body["content"], "ordinary text");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reparse_point_or_symlink_is_omitted_and_rejected() {
        let dir = make_temp_dir("reparse-root");
        let outside = make_temp_dir("reparse-outside");
        fs::write(outside.join("leak.txt"), "outside-secret").unwrap();
        fs::write(dir.join("safe.txt"), "hello").unwrap();

        let link_dir = dir.join("escape_link");
        #[cfg(windows)]
        let linked = {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "mklink", "/J"])
                .arg(&link_dir)
                .arg(&outside);
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.status().map(|s| s.success()).unwrap_or(false)
        };
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, &link_dir).is_ok();

        if linked {
            let mut roots = WorkspaceRoots::new();
            roots.insert("demo", dir.clone());
            let empty = json!({});
            let snap = Snapshot {
                status: &empty,
                providers: &empty,
            };
            let tok_str = "workspace-secret-token-1234567890abcdef";
            let tok = BearerToken::new(tok_str).unwrap();

            // Directory listing omits the junction/symlink
            let tree = route_with_workspace_roots(
                &get_req("/v1/workspace/tree?root=demo", Some(tok_str)),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(tree.status, 200);
            let tv: Value = serde_json::from_slice(&tree.body).unwrap();
            let names: Vec<&str> = tv["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, vec!["safe.txt"]);

            // Direct traversal through junction/symlink returns 403
            let direct_tree = route_with_workspace_roots(
                &get_req("/v1/workspace/tree?root=demo&path=escape_link", Some(tok_str)),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(direct_tree.status, 403);

            let direct_file = route_with_workspace_roots(
                &get_req(
                    "/v1/workspace/file?root=demo&path=escape_link/leak.txt",
                    Some(tok_str),
                ),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(direct_file.status, 403);

            // Clean up junction safely without deleting target contents
            #[cfg(windows)]
            {
                let _ = fs::remove_dir(&link_dir);
            }
            #[cfg(unix)]
            {
                let _ = fs::remove_file(&link_dir);
            }
        }

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    fn run_git(dir: &Path, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(dir);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.output().expect("git command runs")
    }

    fn init_git(dir: &Path) {
        let run = |args: &[&str]| run_git(dir, args);
        assert!(run(&["init", "-b", "main"]).status.success());
        assert!(run(&["config", "user.email", "test@example.com"]).status.success());
        assert!(run(&["config", "user.name", "Test User"]).status.success());
    }

    fn git_response(dir: &Path) -> Value {
        let mut roots = WorkspaceRoots::new();
        roots.add_protected_dir("private vault");
        roots.insert("demo", dir.to_path_buf());
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();

        let r = route_with_workspace_roots(
            &get_req("/v1/workspace/git?root=demo", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(r.status, 200);
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["root"], "demo");
        assert_eq!(v["branch"], "main");
        v
    }

    #[test]
    fn git_route_hides_protected_root_when_show_root_is_disabled() {
        let dir = make_temp_dir("git-root");
        init_git(&dir);
        fs::create_dir(dir.join("Private Vault")).unwrap();
        fs::write(dir.join("Private Vault/notes.txt"), "private").unwrap();
        for args in [
            &["config", "log.showRoot", "false"][..],
            &["add", "-f", "Private Vault"],
            &["commit", "-m", "confidential subject"],
        ] {
            assert!(run_git(&dir, args).status.success());
        }
        let v = git_response(&dir);
        assert_eq!(v["log"], json!([]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_route_reports_unknown_dirty_when_protected_entries_fill_the_cap() {
        let dir = make_temp_dir("git-cap");
        init_git(&dir);
        let hidden = dir.join("Private Vault");
        fs::create_dir(&hidden).unwrap();
        let prefix = "a".repeat(100);
        for i in 0..=MAX_GIT_OUTPUT_BYTES / prefix.len() {
            fs::write(hidden.join(format!("{prefix}{i}.txt")), "").unwrap();
        }
        fs::write(dir.join("zzz-visible.txt"), "").unwrap();
        let v = git_response(&dir);
        assert_eq!(v.get("dirty"), Some(&Value::Null));
        assert_eq!(v["status"], json!([]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_reader_finishes_when_a_descendant_inherits_stdout() {
        let tmp = crate::storage::tests::TempDir::new("git-pipe");
        let output = run_git_bounded(tmp.path(), &[
            "-c", "alias.orbis-pipe-test=!sleep 10 & echo done", "orbis-pipe-test",
        ]).expect("descendant should release the pipe before the reader deadline");
        assert_eq!(output.0.trim(), "done");
        assert!(!output.1);
    }

    #[test]
    fn git_route_returns_branch_dirty_status_and_log() {
        let dir = make_temp_dir("git");
        let run = |args: &[&str]| run_git(&dir, args);
        init_git(&dir);
        fs::write(dir.join("README.md"), "# Hello\n").unwrap();
        assert!(run(&["add", "README.md"]).status.success());
        assert!(run(&["commit", "-m", "initial commit"]).status.success());
        let hidden = dir.join("nested/Private Vault");
        fs::create_dir_all(&hidden).unwrap();
        fs::write(hidden.join("hidden.txt"), "original\n").unwrap();
        assert!(run(&["add", "nested"]).status.success());
        assert!(run(&["commit", "-m", "Update hidden.txt"]).status.success());
        fs::write(dir.join("README.md"), "public\n").unwrap();
        assert!(run(&["commit", "-am", "Mention PRIVATE VAULT/other.txt"]).status.success());
        fs::write(hidden.join("hidden.txt"), "modified\n").unwrap();
        fs::write(dir.join(".env"), "blocked\n").unwrap();
        fs::create_dir_all(dir.join("other/dist")).unwrap();
        fs::write(dir.join("other/dist/hidden.txt"), "blocked\n").unwrap();
        fs::write(dir.join("dirty.txt"), "untracked\n").unwrap();

        let v = git_response(&dir);
        assert_eq!(v["dirty"], 1);
        assert_eq!(v["ahead"], 0);
        assert_eq!(v["behind"], 0);
        let status_arr = v["status"].as_array().unwrap();
        assert_eq!(status_arr.len(), 1);
        assert!(status_arr[0].as_str().unwrap().contains("dirty.txt"));
        let log_arr = v["log"].as_array().unwrap();
        assert_eq!(log_arr.len(), 1);
        assert!(log_arr[0].as_str().unwrap().contains("initial commit"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_config_loads_explicit_roots_or_safe_default() {
        let dir = make_temp_dir("cfg");
        let sub = dir.join("repo_a");
        fs::create_dir_all(&sub).unwrap();

        // Explicit object config
        let cfg_obj = json!({
            "workspace_roots": { "alpha": sub.to_string_lossy() },
            "workspace_protected_dirs": ["SecretsDir"]
        });
        let roots_obj = WorkspaceRoots::from_config(&cfg_obj, &dir, None);
        assert_eq!(roots_obj.names(), vec!["alpha"]);
        assert!(roots_obj.is_blocked_segment("secretsdir"));

        // Explicit empty object stays fail-closed
        let cfg_empty = json!({ "workspace_roots": {} });
        let roots_empty = WorkspaceRoots::from_config(&cfg_empty, &dir, Some(&sub));
        assert!(roots_empty.is_empty());
        let empty = json!({});
        let snap = Snapshot { status: &empty, providers: &empty };
        let token = "workspace-secret-token-1234567890abcdef";
        let auth = BearerToken::new(token).unwrap();
        let map = std::env::home_dir().unwrap().join(".fleet-watch/ARCHITECTURE_MAP.md");
        let path = map.display().to_string().replace('\\', "/").replace(' ', "%20");
        let req = get_req(&format!("{WORKSPACE_FILE_PATH}?path={path}"), Some(token));
        for disabled in [None, Some(&roots_empty)] {
            let res = route_with_workspace_roots(&req, &snap, disabled, Some(&auth), Utc::now());
            assert_eq!(res.status, 503);
            assert!(String::from_utf8_lossy(&res.body).contains("workspace_unavailable"));
        }

        // Absent config falls back to default_repo_root when supplied (absolute or relative to skill_dir)
        let cfg_absent = json!({});
        let roots_default = WorkspaceRoots::from_config(&cfg_absent, &dir, Some(&sub));
        assert_eq!(roots_default.names(), vec!["repo_a"]);
        let roots_rel_default =
            WorkspaceRoots::from_config(&cfg_absent, &dir, Some(Path::new("repo_a")));
        assert_eq!(roots_rel_default.names(), vec!["repo_a"]);

        // Cookie auth: rejected without web_host, accepted with web_host + fw_session cookie
        let ui_html = dir.join("index.html");
        fs::write(&ui_html, "<html></html>").unwrap();
        let web_host = WebHostConfig::new().with_web_ui_index_path(&ui_html);
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();
        let legacy = tok.legacy_browser_cookie();
        let cookie_req = get_req_cookie("/v1/workspace/tree?root=alpha", &legacy);
        let without_wh = route_with_workspace_roots_and_web_host(
            &cookie_req,
            &snap,
            Some(&roots_obj),
            None,
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(without_wh.status, 401);
        let with_wh = route_with_workspace_roots_and_web_host(
            &cookie_req,
            &snap,
            Some(&roots_obj),
            Some(&web_host),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(with_wh.status, 200);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_worktree_dot_git_file_is_omitted_and_blocked() {
        let dir = make_temp_dir("wt-dot-git");
        fs::write(dir.join(".git"), "gitdir: /example/repo/.git/worktrees/wt1\n").unwrap();
        fs::write(dir.join("README.md"), "# Worktree\n").unwrap();

        let mut roots = WorkspaceRoots::new();
        roots.insert("wt", dir.clone());
        let empty = json!({});
        let snap = Snapshot {
            status: &empty,
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();

        let tree = route_with_workspace_roots(
            &get_req("/v1/workspace/tree?root=wt", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(tree.status, 200);
        let tv: Value = serde_json::from_slice(&tree.body).unwrap();
        let names: Vec<&str> = tv["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["README.md"]);

        for blocked in [
            "/v1/workspace/file?root=wt&path=.git",
            "/v1/workspace/file?root=wt&path=.git.",
            "/v1/workspace/file?root=wt&path=.git",
        ] {
            let r = route_with_workspace_roots(
                &get_req(blocked, Some(tok_str)),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(r.status, 403, "expected 403 for {blocked}");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_bracket_count_extracts_ahead_and_behind() {
        assert_eq!(
            parse_bracket_count("main...origin/main [ahead 3, behind 2]", "ahead "),
            3
        );
        assert_eq!(
            parse_bracket_count("main...origin/main [ahead 3, behind 2]", "behind "),
            2
        );
        assert_eq!(parse_bracket_count("main...origin/main", "ahead "), 0);
    }
}
