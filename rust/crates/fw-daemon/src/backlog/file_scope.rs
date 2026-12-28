//! Repository-relative paths that a task may change, classified via the trusted compiled
//! `tools/conflict_policy.json`, plus an isolated `git merge-tree --write-tree` conflict probe.
//!
//! `git merge-tree --write-tree` never touches branch refs, index, or working tree; by running it
//! in an ephemeral bare `GIT_DIR` with `GIT_ALTERNATE_OBJECT_DIRECTORIES`, repo `.git/config`
//! merge drivers cannot execute and temporary merge objects stay out of the source repo's ODB.
use super::{Error, Result};
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{OnceLock, atomic::{AtomicU64, Ordering}, mpsc},
    thread,
    time::{Duration, Instant},
};

const MAX_PATHS: usize = 64;
const MAX_PATH_BYTES: usize = 512;
const MAX_GIT_REF_BYTES: usize = 256;
const MAX_GITDIR_FILE_BYTES: usize = 4096;
const FULL_SHA_LEN: usize = 40;
const POLICY_SCHEMA_VERSION: u32 = 1;
pub(super) const TOTAL_PROBE_BUDGET_SECS: u64 = 6;
const MERGE_TREE_POLL_INTERVAL_MS: u64 = 15;
const MAX_MERGE_TREE_STDOUT_BYTES: usize = 64 * 1024;
const MAX_MERGE_TREE_STDERR_BYTES: usize = 16 * 1024;

const TRUSTED_CONFLICT_POLICY_JSON: &str =
    include_str!("../../../../../tools/conflict_policy.json");

static ISO_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PathClass {
    GeneratedArtifact,
    ImplicitHubLock,
    HardSource,
}

impl PathClass {
    pub(super) fn is_blocking(self) -> bool {
        !matches!(self, Self::GeneratedArtifact)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ConflictEntry {
    pub(crate) path: String,
    pub(super) class: PathClass,
}

/// Trusted classification policy compiled from `tools/conflict_policy.json`.
/// Extra metadata keys are tolerated for forward compatibility.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct ConflictPolicy {
    pub(super) version: u32,
    #[serde(default)]
    pub(super) default_class: String,
    #[serde(default)]
    pub(crate) generated_artifacts: Vec<String>,
    #[serde(default)]
    pub(super) implicit_hub_locks: Vec<String>,
    #[serde(default)]
    pub(super) hard_source: Vec<String>,
    #[serde(default)]
    pub(crate) regenerators: BTreeMap<String, String>,
}

impl ConflictPolicy {
    pub(super) fn from_json_str(raw: &str) -> std::result::Result<Self, &'static str> {
        let parsed: Self = serde_json::from_str(raw).map_err(|_| "invalid_policy_json")?;
        if parsed.version != POLICY_SCHEMA_VERSION {
            return Err("unsupported_policy_version");
        }
        if !parsed.default_class.is_empty() && parsed.default_class != "hard_source" {
            return Err("unsupported_default_class");
        }
        Ok(parsed)
    }

    /// Always returns the compiled-in trusted policy; never reads untrusted worktrees or CWD.
    pub(crate) fn trusted_policy() -> &'static Self {
        static POLICY: OnceLock<ConflictPolicy> = OnceLock::new();
        POLICY.get_or_init(|| {
            Self::from_json_str(TRUSTED_CONFLICT_POLICY_JSON)
                .expect("compiled tools/conflict_policy.json must be valid v1 policy")
        })
    }

    pub(crate) fn classify(&self, path: &str) -> PathClass {
        let Some(norm) = normalize_match_path(path) else {
            return PathClass::HardSource;
        };
        if self.hard_source.iter().any(|p| p != "**" && glob_matches(p, &norm)) {
            return PathClass::HardSource;
        }
        if self.generated_artifacts.iter().any(|p| glob_matches(p, &norm)) {
            return PathClass::GeneratedArtifact;
        }
        if self.implicit_hub_locks.iter().any(|p| glob_matches(p, &norm)) {
            return PathClass::ImplicitHubLock;
        }
        PathClass::HardSource
    }
}

/// Slash-separated paths without `.` parts or a trailing slash. `.` alone is the whole repository.
pub(crate) fn normalize(paths: &[String]) -> Result<Vec<String>> {
    if paths.len() > MAX_PATHS {
        return Err(Error::Invalid);
    }
    let mut scope = Vec::new();
    for path in paths {
        let path = path.trim().replace('\\', "/");
        if path.is_empty()
            || path.len() > MAX_PATH_BYTES
            || path.starts_with('/')
            || path.contains(':')
            || path.chars().any(char::is_control)
        {
            return Err(Error::Invalid);
        }
        let parts: Vec<_> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        if parts.contains(&"..") {
            return Err(Error::Invalid);
        }
        let path = if parts.is_empty() { ".".to_owned() } else { parts.join("/") };
        if !scope.contains(&path) {
            scope.push(path);
        }
    }
    Ok(scope)
}

/// Normalizes a path for policy matching. Rejects `..` segments or control characters so
/// traversal spellings fail closed to `PathClass::HardSource`.
pub(crate) fn normalize_match_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let mut parts = Vec::new();
    for part in trimmed.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        parts.push(part.to_lowercase());
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn wildcard_dp<P, T>(
    pat: &[P],
    text: &[T],
    is_star: impl Fn(&P) -> bool,
    matches_one: impl Fn(&P, &T) -> bool,
) -> bool {
    let mut prev = vec![false; text.len() + 1];
    prev[0] = true;
    for p in pat {
        let mut curr = vec![false; text.len() + 1];
        if is_star(p) {
            curr[0] = prev[0];
            for j in 1..=text.len() {
                curr[j] = prev[j] || curr[j - 1];
            }
        } else {
            for j in 1..=text.len() {
                curr[j] = prev[j - 1] && matches_one(p, &text[j - 1]);
            }
        }
        prev = curr;
    }
    prev[text.len()]
}

fn segment_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    wildcard_dp(&p, &t, |&c| c == '*', |&pc, &tc| pc == '?' || pc == tc)
}

pub(crate) fn glob_matches(pattern: &str, normalized_path: &str) -> bool {
    let Some(pat_norm) = normalize_match_path(pattern) else {
        return false;
    };
    literal_glob_matches(&pat_norm, normalized_path)
}

/// Match Git's literal, case-sensitive path records without normalizing either side.
pub(crate) fn literal_glob_matches(pattern: &str, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let p_segs: Vec<&str> = pattern.split('/').collect();
    let s_segs: Vec<&str> = path.split('/').collect();
    wildcard_dp(&p_segs, &s_segs, |&s| s == "**", |&p, &s| segment_matches(p, s))
}

// Compare only the parts before the first wildcard. This can report an overlap
// that a full match would not, but never misses one. Case is ignored because
// Windows and macOS checkouts treat both spellings as one file.
fn fixed_parts(path: &str) -> Vec<String> {
    path.split('/')
        .take_while(|part| !part.contains(['*', '?', '[', '{']))
        .filter(|part| *part != ".")
        .map(str::to_lowercase)
        .collect()
}

/// Returns blocking (`hard_source` or `implicit_hub_lock`) path overlaps between `a` and `b`.
/// Overlaps confined to `generated_artifacts` are ignored so parallel slices can regenerate them.
pub(super) fn find_conflicts_with_policy(
    a: &[String],
    b: &[String],
    policy: &ConflictPolicy,
) -> Vec<ConflictEntry> {
    let a = Reservations::new(a, policy);
    let b = Reservations::new(b, policy);
    a.conflicts(&b)
}

/// Classify each scope once, even when a train compares it with many other scopes.
pub(crate) struct Reservations<'a>(Vec<(&'a str, Vec<String>, PathClass)>);

impl<'a> Reservations<'a> {
    pub(crate) fn new(paths: &'a [String], policy: &ConflictPolicy) -> Self {
        Self(paths.iter().filter_map(|path| {
            let class = policy.classify(path);
            class.is_blocking().then(|| (path.as_str(), fixed_parts(path), class))
        }).collect())
    }

    pub(crate) fn conflicts(&self, other: &Self) -> Vec<ConflictEntry> {
        let mut found: BTreeMap<String, PathClass> = BTreeMap::new();
        for &(pa, ref a_parts, class_a) in &self.0 {
            for &(pb, ref b_parts, class_b) in &other.0 {
                if !a_parts.iter().zip(b_parts).all(|(x, y)| x == y) {
                    continue;
                }
                let reported = if b_parts.len() >= a_parts.len() { pb } else { pa };
                let class =
                    if class_a == PathClass::ImplicitHubLock || class_b == PathClass::ImplicitHubLock {
                        PathClass::ImplicitHubLock
                    } else {
                        PathClass::HardSource
                    };
                found
                    .entry(reported.to_owned())
                    .and_modify(|existing| {
                        if class == PathClass::ImplicitHubLock {
                            *existing = PathClass::ImplicitHubLock;
                        }
                    })
                    .or_insert(class);
            }
        }
        found.into_iter().map(|(path, class)| ConflictEntry { path, class }).collect()
    }
}

pub(super) fn parse(json: Option<String>) -> Result<Vec<String>> {
    json.map_or(Ok(Vec::new()), |s| serde_json::from_str(&s).map_err(|_| Error::Unavailable))
}

pub(super) fn store(scope: &[String]) -> Result<Option<String>> {
    if scope.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(scope).map(Some).map_err(|_| Error::Invalid)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MergeTreeProbe {
    Clean { tree_oid: String },
    GeneratedOnly { tree_oid: String, generated_paths: Vec<String> },
    Conflict { tree_oid: String, blocking: Vec<ConflictEntry>, generated_paths: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MergeProbeError {
    InvalidRef,
    InvalidRepo,
    OutputTruncated,
    EmptyConflictOutput,
    GitUnavailable,
    GitTimedOut,
    GitFailed(String),
}

fn is_unc_or_device_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let bad_raw = raw.is_empty()
        || raw.chars().any(char::is_control)
        || raw.starts_with(r"\\")
        || raw.starts_with("//");
    #[cfg(windows)]
    let bad_prefix = matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(p))
            if matches!(
                p.kind(),
                std::path::Prefix::UNC(_, _)
                    | std::path::Prefix::VerbatimUNC(_, _)
                    | std::path::Prefix::DeviceNS(_)
            )
    );
    #[cfg(not(windows))]
    let bad_prefix = false;
    bad_raw || bad_prefix
}

fn read_small_text(path: &Path) -> std::result::Result<String, MergeProbeError> {
    let file = std::fs::File::open(path).map_err(|_| MergeProbeError::InvalidRepo)?;
    let (bytes, truncated) =
        read_bounded(file, MAX_GITDIR_FILE_BYTES).map_err(|_| MergeProbeError::InvalidRepo)?;
    if truncated {
        return Err(MergeProbeError::InvalidRepo);
    }
    String::from_utf8(bytes).map_err(|_| MergeProbeError::InvalidRepo)
}

fn validate_safe_dir(dir: &Path) -> std::result::Result<(), MergeProbeError> {
    if is_unc_or_device_path(dir)
        || crate::storage::verify_dir_no_reparse(dir).is_err()
        || !dir.is_dir()
    {
        return Err(MergeProbeError::InvalidRepo);
    }
    Ok(())
}

fn resolve_pointer_dir(base: &Path, ptr_file: &Path, prefix: Option<&str>) -> std::result::Result<PathBuf, MergeProbeError> {
    let text = read_small_text(ptr_file)?;
    let first = text.lines().next().ok_or(MergeProbeError::InvalidRepo)?;
    let raw = match prefix {
        Some(p) => first.strip_prefix(p).ok_or(MergeProbeError::InvalidRepo)?,
        None => first,
    }.trim();
    if raw.is_empty() || is_unc_or_device_path(Path::new(raw)) {
        return Err(MergeProbeError::InvalidRepo);
    }
    let p = Path::new(raw);
    let resolved = if p.is_relative() { base.join(p) } else { p.to_path_buf() };
    validate_safe_dir(&resolved)?;
    Ok(resolved)
}

/// Validates that `path` is a safe local git checkout (non-UNC, no symlink/reparse points,
/// existing directory with a non-symlink `.git` directory or validated worktree pointer file).
pub(super) fn validate_checkout_path(path: &Path) -> std::result::Result<(), MergeProbeError> {
    validate_safe_dir(path)?;
    let dot_git = path.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).map_err(|_| MergeProbeError::InvalidRepo)?;
    if crate::storage::is_reparse_or_symlink(&meta) || (!meta.is_dir() && !meta.is_file()) {
        return Err(MergeProbeError::InvalidRepo);
    }
    if meta.is_file() {
        let gitdir = resolve_pointer_dir(path, &dot_git, Some("gitdir:"))?;
        let common_ptr = gitdir.join("commondir");
        if let Ok(cmeta) = std::fs::symlink_metadata(&common_ptr) {
            if crate::storage::is_reparse_or_symlink(&cmeta) || !cmeta.is_file() {
                return Err(MergeProbeError::InvalidRepo);
            }
            resolve_pointer_dir(&gitdir, &common_ptr, None)?;
        }
    }
    Ok(())
}

pub(super) fn is_git_checkout(path: &Path) -> bool {
    validate_checkout_path(path).is_ok()
}

pub(super) fn validate_git_ref(reference: &str) -> std::result::Result<&str, MergeProbeError> {
    let trimmed = reference.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_GIT_REF_BYTES
        || trimmed.starts_with(['-', '/'])
        || trimmed.ends_with('/')
        || trimmed.ends_with(".lock")
        || trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains("@{")
        || trimmed == "@"
        || !trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b'/' | b'-' | b'#' | b'+' | b'@')
        })
    {
        return Err(MergeProbeError::InvalidRef);
    }
    Ok(trimmed)
}

fn valid_hex_oid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (trimmed.len() == FULL_SHA_LEN && trimmed.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| trimmed.to_ascii_lowercase())
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&chunk[..n.min(remaining)]);
                }
                if n > remaining {
                    truncated = true;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok((out, truncated))
}

struct GitCommandOutput {
    code: Option<i32>,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
}

fn configure_isolated_git_env(cmd: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().to_ascii_uppercase().starts_with("GIT_") {
            cmd.env_remove(&key);
        }
    }
    let null_cfg = if cfg!(windows) { "NUL" } else { "/dev/null" };
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_cfg)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
}

fn run_git_command(
    mut cmd: Command,
    deadline: Instant,
) -> std::result::Result<GitCommandOutput, MergeProbeError> {
    if Instant::now() >= deadline {
        return Err(MergeProbeError::GitTimedOut);
    }
    let mut child = ChildGuard::spawn_in_tree(&mut cmd).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            MergeProbeError::GitUnavailable
        } else {
            MergeProbeError::GitFailed("spawn_failed".into())
        }
    })?;
    let stdout = child
        .child_mut()
        .stdout
        .take()
        .ok_or_else(|| MergeProbeError::GitFailed("missing_stdout".into()))?;
    let stderr = child
        .child_mut()
        .stderr
        .take()
        .ok_or_else(|| MergeProbeError::GitFailed("missing_stderr".into()))?;

    let (tx_out, rx_out) = mpsc::sync_channel(1);
    let (tx_err, rx_err) = mpsc::sync_channel(1);
    let h_out = thread::Builder::new()
        .name("fw-scope-mt-out".into())
        .spawn(move || { let _ = tx_out.send(read_bounded(stdout, MAX_MERGE_TREE_STDOUT_BYTES)); })
        .map_err(|_| MergeProbeError::GitFailed("reader_spawn_failed".into()))?;
    let h_err = thread::Builder::new()
        .name("fw-scope-mt-err".into())
        .spawn(move || { let _ = tx_err.send(read_bounded(stderr, MAX_MERGE_TREE_STDERR_BYTES)); })
        .map_err(|_| MergeProbeError::GitFailed("reader_spawn_failed".into()))?;

    let status = loop {
        match child.try_wait_exited() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                drop(child);
                let _ = (h_out.join(), h_err.join());
                return Err(MergeProbeError::GitTimedOut);
            }
            Ok(None) => thread::sleep(Duration::from_millis(MERGE_TREE_POLL_INTERVAL_MS)),
            Err(_) => {
                drop(child);
                let _ = (h_out.join(), h_err.join());
                return Err(MergeProbeError::GitFailed("wait_failed".into()));
            }
        }
    };
    drop(child);
    let _ = (h_out.join(), h_err.join());
    let (stdout, stdout_truncated) = rx_out
        .try_recv()
        .ok()
        .and_then(std::result::Result::ok)
        .ok_or_else(|| MergeProbeError::GitFailed("stdout_read_failed".into()))?;
    let stderr = rx_err.try_recv().ok().and_then(std::result::Result::ok).map_or_else(Vec::new, |(b, _)| b);
    Ok(GitCommandOutput { code: status.code(), stdout, stdout_truncated, stderr })
}

fn run_repo_git_readonly(
    repo_path: &Path,
    args: &[&str],
    deadline: Instant,
) -> std::result::Result<GitCommandOutput, MergeProbeError> {
    validate_checkout_path(repo_path)?;
    let mut cmd = fw_core::child_env::command("git", fw_core::child_env::Child::Tool);
    configure_isolated_git_env(&mut cmd);
    cmd.args(["-C"]).arg(repo_path).args([
        "-c", "core.fsmonitor=false", "-c", "core.hooksPath=", "--no-replace-objects",
    ]);
    cmd.args(args);
    run_git_command(cmd, deadline)
}

struct IsolatedBareGitDir(PathBuf);

impl IsolatedBareGitDir {
    fn create(deadline: Instant) -> std::result::Result<Self, MergeProbeError> {
        let seq = ISO_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let nonce = crate::storage::nonce()
            .map_err(|_| MergeProbeError::GitFailed("nonce_failed".into()))?;
        let dir = std::env::temp_dir().join(format!("fw-scope-mt-{}-{seq}-{nonce}", std::process::id()));
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let created = std::fs::create_dir(&dir);
        created.map_err(|_| MergeProbeError::GitFailed("isolated_git_dir_failed".into()))?;
        let guard = Self(dir);
        let mut cmd = fw_core::child_env::command("git", fw_core::child_env::Child::Tool);
        configure_isolated_git_env(&mut cmd);
        cmd.current_dir(guard.path())
            .args(["init", "--bare", "--quiet", "--object-format=sha1", "--template="])
            .arg(guard.path());
        let out = run_git_command(cmd, deadline)?;
        if out.code != Some(0) {
            return Err(MergeProbeError::GitFailed("isolated_git_init_failed".into()));
        }
        Ok(guard)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for IsolatedBareGitDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn resolve_probe_inputs(
    repo_path: &Path, base: &str, head_a: &str, head_b: &str, deadline: Instant,
) -> std::result::Result<(PathBuf, String, String, String), MergeProbeError> {
    let (base_arg, a_arg, b_arg) = (
        format!("{base}^{{commit}}"),
        format!("{head_a}^{{commit}}"),
        format!("{head_b}^{{commit}}"),
    );
    let output = run_repo_git_readonly(
        repo_path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir", &base_arg, &a_arg, &b_arg],
        deadline,
    )?;
    if output.stdout_truncated {
        return Err(MergeProbeError::OutputTruncated);
    }
    if output.code != Some(0) {
        let msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(MergeProbeError::GitFailed(if msg.is_empty() { "rev_parse_failed".into() } else { msg }));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.len() != 4 {
        return Err(MergeProbeError::GitFailed("unexpected_rev_parse_output".into()));
    }
    let common_dir = PathBuf::from(lines[0]);
    let objects_dir = common_dir.join("objects");
    validate_safe_dir(&common_dir)?;
    validate_safe_dir(&objects_dir)?;
    let oid = |s: &str, err: &str| valid_hex_oid(s).ok_or_else(|| MergeProbeError::GitFailed(err.into()));
    Ok((
        objects_dir,
        oid(lines[1], "invalid_base_oid")?,
        oid(lines[2], "invalid_head_a_oid")?,
        oid(lines[3], "invalid_head_b_oid")?,
    ))
}

fn parse_merge_tree_output(
    code: Option<i32>, stdout: &[u8], stdout_truncated: bool, stderr: &[u8], policy: &ConflictPolicy,
) -> std::result::Result<MergeTreeProbe, MergeProbeError> {
    if stdout_truncated {
        return Err(MergeProbeError::OutputTruncated);
    }
    let mut fields = stdout.split(|&b| b == 0);
    let first = fields.next().map(|raw| String::from_utf8_lossy(raw).into_owned());
    let err_msg = |fallback: &str| {
        let msg = String::from_utf8_lossy(stderr).trim().to_owned();
        MergeProbeError::GitFailed(if msg.is_empty() { fallback.into() } else { msg })
    };
    match code {
        Some(0) => {
            let tree_oid = first.as_deref().and_then(valid_hex_oid).ok_or_else(|| MergeProbeError::GitFailed("invalid_tree_oid".into()))?;
            Ok(MergeTreeProbe::Clean { tree_oid })
        }
        Some(1) => {
            let tree_oid = first.as_deref().and_then(valid_hex_oid).ok_or_else(|| err_msg("merge_tree_invalid_conflict_output"))?;
            let (mut blocking_map, mut generated_paths) = (BTreeMap::new(), Vec::new());
            for raw_path in fields.take_while(|p| !p.is_empty()) {
                let path = String::from_utf8_lossy(raw_path).into_owned();
                let class = policy.classify(&path);
                if class.is_blocking() {
                    blocking_map.insert(path, class);
                } else if !generated_paths.contains(&path) {
                    generated_paths.push(path);
                }
            }
            generated_paths.sort();
            if blocking_map.is_empty() && generated_paths.is_empty() {
                return Err(MergeProbeError::EmptyConflictOutput);
            }
            if blocking_map.is_empty() {
                Ok(MergeTreeProbe::GeneratedOnly { tree_oid, generated_paths })
            } else {
                let blocking = blocking_map.into_iter().map(|(path, class)| ConflictEntry { path, class }).collect();
                Ok(MergeTreeProbe::Conflict { tree_oid, blocking, generated_paths })
            }
        }
        other => {
            let fallback = format!("merge_tree_exit_{}", other.map_or_else(|| "signal".to_owned(), |c| c.to_string()));
            Err(err_msg(&fallback))
        }
    }
}

/// Read-only `git merge-base` helper bounded by `deadline`.
pub(super) fn resolve_merge_base_by(
    repo_path: &Path, head_a: &str, head_b: &str, deadline: Instant,
) -> std::result::Result<String, MergeProbeError> {
    let (head_a, head_b) = (validate_git_ref(head_a)?, validate_git_ref(head_b)?);
    let output = run_repo_git_readonly(repo_path, &["merge-base", "--", head_a, head_b], deadline)?;
    if output.stdout_truncated {
        return Err(MergeProbeError::OutputTruncated);
    }
    if output.code != Some(0) {
        let msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(MergeProbeError::GitFailed(if msg.is_empty() { "merge_base_failed".into() } else { msg }));
    }
    let line = String::from_utf8_lossy(&output.stdout);
    valid_hex_oid(line.lines().next().unwrap_or(""))
        .ok_or_else(|| MergeProbeError::GitFailed("invalid_merge_base_oid".into()))
}

/// Runs `git merge-tree --write-tree --merge-base=<base> <head_a> <head_b>` inside an ephemeral
/// bare `GIT_DIR` with `GIT_ALTERNATE_OBJECT_DIRECTORIES` so repo-controlled `.git/config` merge
/// drivers cannot execute and temporary merge objects never touch the source repo's ODB.
pub(super) fn probe_merge_tree_conflicts_by(
    repo_path: &Path,
    base: &str,
    head_a: &str,
    head_b: &str,
    policy: &ConflictPolicy,
    deadline: Instant,
) -> std::result::Result<MergeTreeProbe, MergeProbeError> {
    let (base, head_a, head_b) = (validate_git_ref(base)?, validate_git_ref(head_a)?, validate_git_ref(head_b)?);
    let (objects_dir, base_oid, a_oid, b_oid) =
        resolve_probe_inputs(repo_path, base, head_a, head_b, deadline)?;
    let sep = if cfg!(windows) { ';' } else { ':' };
    let alt_objs = objects_dir.to_string_lossy();
    if alt_objs.is_empty() || alt_objs.contains([sep, '\0', '\n', '\r', '"']) {
        return Err(MergeProbeError::InvalidRepo);
    }
    let iso = IsolatedBareGitDir::create(deadline)?;
    let merge_base_arg = format!("--merge-base={base_oid}");
    let mut cmd = fw_core::child_env::command("git", fw_core::child_env::Child::Tool);
    configure_isolated_git_env(&mut cmd);
    cmd.current_dir(iso.path())
        .env("GIT_DIR", iso.path())
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &objects_dir)
        .args([
            "-c", "core.bare=true", "--no-replace-objects", "merge-tree", "--write-tree",
            "--name-only", "--no-messages", "-z", &merge_base_arg, "--", &a_oid, &b_oid,
        ]);
    let output = run_git_command(cmd, deadline)?;
    parse_merge_tree_output(output.code, &output.stdout, output.stdout_truncated, &output.stderr, policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(paths: &[&str]) -> Vec<String> {
        normalize(&paths.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
    }

    fn overlap(a: &[String], b: &[String]) -> bool {
        !find_conflicts_with_policy(a, b, ConflictPolicy::trusted_policy()).is_empty()
    }

    #[test]
    fn paths_overlap_when_one_contains_the_other() {
        for (a, b, expected) in [
            ("src/a.rs", "src/a.rs", true),
            ("src", "./src/a.rs", true),
            ("SRC\\A.rs", "src/a.rs", true),
            ("src/*.rs", "src/http/mod.rs", true),
            ("**/*.md", "src/a.rs", true),
            (".", "src/a.rs", true),
            ("src/a", "src/ab", false),
            ("src/a.rs", "src/b.rs", false),
        ] {
            assert_eq!(overlap(&scope(&[a]), &scope(&[b])), expected, "{a} {b}");
            assert_eq!(overlap(&scope(&[b]), &scope(&[a])), expected, "{b} {a}");
        }
        assert!(!overlap(&[], &scope(&["src"])));
        assert_eq!(scope(&["src/", "./src", "src"]), ["src"]);
        for bad in ["", "/etc", "C:\\x", "../x", "a/../b", "a\nb"] {
            assert_eq!(normalize(&[bad.into()]), Err(Error::Invalid), "{bad:?}");
        }
        assert_eq!(normalize(&vec!["a".into(); MAX_PATHS + 1]), Err(Error::Invalid));
    }

    #[test]
    fn trusted_policy_validates_schema_blocks_traversal_and_enforces_hard_source_precedence() {
        let policy = ConflictPolicy::trusted_policy();
        assert_eq!(policy.version, 1);
        assert_eq!(
            ConflictPolicy::from_json_str(r#"{"version": 2}"#),
            Err("unsupported_policy_version")
        );
        for generated in [
            "docs/ARCHITECTURE_MAP.md", "docs/FEATURE_CATALOG.md", "docs/openapi.v1.json",
            "desktop/src/generated/v1-contract.ts", "mobile/src/generated/v1-client.ts",
            "web/assets/generated/v1-routes.js",
        ] {
            assert_eq!(policy.classify(generated), PathClass::GeneratedArtifact, "{generated}");
        }
        for hub in [
            "rust/Cargo.toml", "rust/Cargo.lock", "rust/crates/fw-daemon/src/lib.rs",
            "rust/crates/fw-core/src/lib.rs", "rust/crates/fw-contract/src/lib.rs",
        ] {
            assert_eq!(policy.classify(hub), PathClass::ImplicitHubLock, "{hub}");
        }
        for traversal in [
            "../docs/ARCHITECTURE_MAP.md", "docs/sub/../ARCHITECTURE_MAP.md",
            "desktop/src/generated/../App.tsx",
        ] {
            assert_eq!(policy.classify(traversal), PathClass::HardSource, "{traversal}");
        }
        let override_json = concat!(
            r#"{"version":1,"default_class":"hard_source","#,
            r#""generated_artifacts":["desktop/src/generated/**"],"#,
            r#""hard_source":["desktop/src/generated/manual.ts"]}"#
        );
        let override_policy = ConflictPolicy::from_json_str(override_json).unwrap();
        assert_eq!(override_policy.classify("desktop/src/generated/manual.ts"), PathClass::HardSource);
        assert_eq!(
            override_policy.classify("desktop/src/generated/auto.ts"),
            PathClass::GeneratedArtifact
        );
    }

    #[test]
    fn fail_closed_on_truncation_empty_exit_one_unc_paths_and_bad_refs() {
        let policy = ConflictPolicy::trusted_policy();
        let oid = "a".repeat(FULL_SHA_LEN);
        let huge = vec![b'x'; MAX_MERGE_TREE_STDOUT_BYTES + 128];
        let (buf, truncated) = read_bounded(huge.as_slice(), MAX_MERGE_TREE_STDOUT_BYTES).unwrap();
        assert_eq!(buf.len(), MAX_MERGE_TREE_STDOUT_BYTES);
        assert!(truncated);
        assert_eq!(
            parse_merge_tree_output(Some(1), &buf, true, b"", policy),
            Err(MergeProbeError::OutputTruncated)
        );
        let empty_conflict = format!("{oid}\0\0");
        assert_eq!(
            parse_merge_tree_output(Some(1), empty_conflict.as_bytes(), false, b"", policy),
            Err(MergeProbeError::EmptyConflictOutput)
        );
        for unc in [r"\\server\share\repo", "//server/share/repo"] {
            assert_eq!(validate_checkout_path(Path::new(unc)), Err(MergeProbeError::InvalidRepo));
        }
        assert_eq!(validate_git_ref("feat/fix#42+hotfix@v2"), Ok("feat/fix#42+hotfix@v2"));
        for bad in ["--upload-pack=bad", "a..b", "a@{0}", "a;rm", "@", "ref.lock"] {
            assert_eq!(validate_git_ref(bad), Err(MergeProbeError::InvalidRef), "{bad}");
        }
    }
}
