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
    storage::{
        is_reparse_or_symlink, open_local_file, verify_dir_no_reparse, verify_file_no_reparse,
    },
};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, json_response};
use serde::Serialize;
use serde_json::{Value, json};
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

#[cfg(all(test, windows))]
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

pub use crate::ports::projects::WorkspaceRoots;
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
    pub fn from_config(config: &Value, skill_dir: &Path, default_repo_root: Option<&Path>) -> Self {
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

    pub(crate) fn permits_project(
        &self,
        name: &str,
        policy: &fw_core::file_policy::FilePolicy,
    ) -> bool {
        !name.trim().is_empty()
            && resolve_safe_path(self, name, "").is_ok_and(|(_, path, _)| {
                path.is_dir() && crate::file_policy::visible_path(&path, policy)
            })
    }

    /// Sorted list of configured root names.
    pub fn names(&self) -> Vec<String> {
        self.roots.keys().cloned().collect()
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
        ".pem",
        ".key",
        ".p8",
        ".p12",
        ".pfx",
        ".jks",
        ".keystore",
        ".seed",
        ".der",
        ".kdbx",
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

pub(crate) use crate::ports::query::percent_decode;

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
    Ok((
        rname.to_string(),
        canonical_target,
        canonical_parts.join("/"),
    ))
}


#[cfg(test)]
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

#[cfg(test)]
thread_local! {
    pub(crate) static CONTEXT_GIT_SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// The context packet needs only two local facts. Keep the richer porcelain
// and history runner private to the browsing routes.
pub(crate) fn run_git_bounded(root: &Path, args: &[&str]) -> Option<(String, bool)> {
    // Only workspace context permits discovery. Stop at the nearest checkout marker.
    let directory = root.canonicalize().ok()?;
    if !directory.is_dir() {
        return None;
    }
    let checkout = directory.ancestors().find(|path| path.join(".git").symlink_metadata().is_ok())?;
    if !matches!(args, ["branch", "--show-current"] | ["rev-parse", "--verify", "HEAD"]) {
        return None;
    }
    let git_dir = crate::worktrees::validate_workspace_git_dir(checkout, GIT_COMMAND_TIMEOUT).ok()??;
    if let Some(repo) = fw_core::git_read::Repository::open(checkout).filter(|repo| !repo.has_includes()) {
        let value = if args[0] == "branch" {
            repo.branch().unwrap_or_default()
        } else {
            repo.head()?
        };
        return (value.len() <= MAX_GIT_OUTPUT_BYTES).then_some((value, false));
    }
    let mut drivers = std::collections::BTreeSet::new();
    crate::worktrees::collect_filter_drivers(
        crate::worktrees::readonly_git_command(&git_dir, checkout),
        &mut drivers,
        GIT_COMMAND_TIMEOUT,
    )
    .ok()?;
    let mut command = crate::worktrees::readonly_git_command(&git_dir, checkout);
    crate::worktrees::neutralize_filter_drivers(&mut command, &drivers);
    command.stderr(Stdio::null()).args(args);
    let (out, truncated) = browsing::capture_git(command)?;
    (!truncated).then(|| (out.trim_end().to_owned(), false))
}

pub(crate) use browsing::{respond_file, respond_git, respond_tree};

mod browsing {
    use super::*;
    include!("workspace_routes/browsing.rs");

    #[cfg(test)]
    mod tests {
        include!("workspace_routes/tests.rs");
    }
}
