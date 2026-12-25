//! Repository-relative paths that a task may change, classified via `tools/conflict_policy.json`,
//! plus a non-mutating `git merge-tree --write-tree` pre-dispatch conflict probe.
use super::{Error, Result};
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

const MAX_PATHS: usize = 64;
const MAX_PATH_BYTES: usize = 512;
const MAX_GIT_REF_BYTES: usize = 256;
const FULL_SHA_LEN: usize = 40;
const MERGE_TREE_TIMEOUT_SECS: u64 = 15;
const MERGE_TREE_POLL_INTERVAL_MS: u64 = 15;
const MAX_MERGE_TREE_STDOUT_BYTES: usize = 64 * 1024;
const MAX_MERGE_TREE_STDERR_BYTES: usize = 16 * 1024;
const CONFLICT_POLICY_REL_PATH: &str = "tools/conflict_policy.json";

const EMBEDDED_CONFLICT_POLICY_JSON: &str = r#"{
  "version": 1,
  "default_class": "hard_source",
  "generated_artifacts": [
    "docs/ARCHITECTURE_MAP.md",
    "docs/FEATURE_CATALOG.md",
    "docs/openapi.v1.json",
    "desktop/src/generated/**",
    "mobile/src/generated/**",
    "web/assets/generated/**"
  ],
  "implicit_hub_locks": [
    "rust/Cargo.toml",
    "rust/Cargo.lock",
    "rust/crates/fw-daemon/src/lib.rs",
    "rust/crates/fw-core/src/lib.rs",
    "rust/crates/fw-contract/src/lib.rs"
  ],
  "hard_source": [
    "**"
  ]
}"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PathClass {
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
pub(super) struct ConflictEntry {
    pub(super) path: String,
    pub(super) class: PathClass,
}

/// Classification policy loaded from `tools/conflict_policy.json` with an embedded fallback.
/// Tolerates extra metadata fields (such as `regenerators`) for forward compatibility on disk.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(super) struct ConflictPolicy {
    #[serde(default)]
    pub(super) generated_artifacts: Vec<String>,
    #[serde(default)]
    pub(super) implicit_hub_locks: Vec<String>,
    #[serde(default)]
    pub(super) hard_source: Vec<String>,
}

impl ConflictPolicy {
    pub(super) fn embedded_default() -> Self {
        serde_json::from_str(EMBEDDED_CONFLICT_POLICY_JSON).unwrap_or_else(|_| Self {
            generated_artifacts: vec![
                "docs/ARCHITECTURE_MAP.md".into(),
                "docs/FEATURE_CATALOG.md".into(),
                "docs/openapi.v1.json".into(),
                "desktop/src/generated/**".into(),
                "mobile/src/generated/**".into(),
                "web/assets/generated/**".into(),
            ],
            implicit_hub_locks: vec![
                "rust/Cargo.toml".into(),
                "rust/Cargo.lock".into(),
                "rust/crates/fw-daemon/src/lib.rs".into(),
                "rust/crates/fw-core/src/lib.rs".into(),
                "rust/crates/fw-contract/src/lib.rs".into(),
            ],
            hard_source: vec!["**".into()],
        })
    }

    pub(super) fn load_from_path(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        let parsed: Self = serde_json::from_str(&raw).ok()?;
        if parsed.generated_artifacts.is_empty() && parsed.implicit_hub_locks.is_empty() {
            return None;
        }
        Some(parsed)
    }

    pub(super) fn load_from_repo(repo_root: &Path) -> Self {
        Self::load_from_path(&repo_root.join(CONFLICT_POLICY_REL_PATH))
            .unwrap_or_else(Self::embedded_default)
    }

    pub(super) fn default_policy() -> &'static Self {
        static POLICY: OnceLock<ConflictPolicy> = OnceLock::new();
        POLICY.get_or_init(|| {
            let candidates = [
                std::env::current_dir().ok().map(|d| d.join(CONFLICT_POLICY_REL_PATH)),
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::parent)
                    .map(|root| root.join(CONFLICT_POLICY_REL_PATH)),
            ];
            for candidate in candidates.into_iter().flatten() {
                if let Some(policy) = Self::load_from_path(&candidate) {
                    return policy;
                }
            }
            Self::embedded_default()
        })
    }

    pub(super) fn classify(&self, path: &str) -> PathClass {
        let normalized = normalize_match_path(path);
        if self.generated_artifacts.iter().any(|p| glob_matches(p, &normalized)) {
            return PathClass::GeneratedArtifact;
        }
        if self.implicit_hub_locks.iter().any(|p| glob_matches(p, &normalized)) {
            return PathClass::ImplicitHubLock;
        }
        PathClass::HardSource
    }
}

/// Slash-separated paths without `.` parts or a trailing slash. `.` alone is the whole repository.
pub(super) fn normalize(paths: &[String]) -> Result<Vec<String>> {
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

fn normalize_match_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("/")
}

fn segment_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut prev = vec![false; t.len() + 1];
    prev[0] = true;
    for &pc in &p {
        let mut curr = vec![false; t.len() + 1];
        if pc == '*' {
            curr[0] = prev[0];
            for j in 1..=t.len() {
                curr[j] = prev[j] || curr[j - 1];
            }
        } else {
            for j in 1..=t.len() {
                curr[j] = prev[j - 1] && (pc == '?' || pc == t[j - 1]);
            }
        }
        prev = curr;
    }
    prev[t.len()]
}

fn glob_matches(pattern: &str, normalized_path: &str) -> bool {
    let pat_norm = normalize_match_path(pattern);
    if pat_norm.is_empty() || normalized_path.is_empty() {
        return false;
    }
    let p_segs: Vec<&str> = pat_norm.split('/').collect();
    let s_segs: Vec<&str> = normalized_path.split('/').collect();
    let mut prev = vec![false; s_segs.len() + 1];
    prev[0] = true;
    for &pseg in &p_segs {
        let mut curr = vec![false; s_segs.len() + 1];
        if pseg == "**" {
            curr[0] = prev[0];
            for j in 1..=s_segs.len() {
                curr[j] = prev[j] || curr[j - 1];
            }
        } else {
            for j in 1..=s_segs.len() {
                curr[j] = prev[j - 1] && segment_matches(pseg, s_segs[j - 1]);
            }
        }
        prev = curr;
    }
    prev[s_segs.len()]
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
    let mut found: BTreeMap<String, PathClass> = BTreeMap::new();
    for pa in a {
        let class_a = policy.classify(pa);
        if !class_a.is_blocking() {
            continue;
        }
        let a_parts = fixed_parts(pa);
        for pb in b {
            let class_b = policy.classify(pb);
            if !class_b.is_blocking() {
                continue;
            }
            let b_parts = fixed_parts(pb);
            if !a_parts.iter().zip(&b_parts).all(|(x, y)| x == y) {
                continue;
            }
            let reported = if b_parts.len() >= a_parts.len() { pb } else { pa };
            let class = if class_a == PathClass::ImplicitHubLock || class_b == PathClass::ImplicitHubLock {
                PathClass::ImplicitHubLock
            } else {
                PathClass::HardSource
            };
            found
                .entry(reported.clone())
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

#[cfg(test)]
fn overlap(a: &[String], b: &[String]) -> bool {
    !find_conflicts_with_policy(a, b, ConflictPolicy::default_policy()).is_empty()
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
    Clean {
        tree_oid: String,
    },
    GeneratedOnly {
        tree_oid: String,
        generated_paths: Vec<String>,
    },
    Conflict {
        tree_oid: String,
        blocking: Vec<ConflictEntry>,
        generated_paths: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MergeProbeError {
    InvalidRef,
    InvalidRepo,
    GitUnavailable,
    GitTimedOut,
    GitFailed(String),
}

pub(super) fn is_git_checkout(path: &Path) -> bool {
    path.is_dir() && path.join(".git").exists()
}

pub(super) fn validate_git_ref(reference: &str) -> std::result::Result<&str, MergeProbeError> {
    let trimmed = reference.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_GIT_REF_BYTES
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains("@{")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
    {
        return Err(MergeProbeError::InvalidRef);
    }
    Ok(trimmed)
}

fn valid_hex_oid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == FULL_SHA_LEN && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(out)
}

struct GitCommandOutput {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_git_readonly(
    repo_path: &Path,
    args: &[&str],
) -> std::result::Result<GitCommandOutput, MergeProbeError> {
    if !repo_path.is_dir() {
        return Err(MergeProbeError::InvalidRepo);
    }
    let mut cmd: Command = fw_core::child_env::command("git", fw_core::child_env::Child::Tool);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .arg("-C")
        .arg(repo_path)
        .arg("--no-replace-objects")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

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
        .spawn(move || {
            let _ = tx_out.send(read_bounded(stdout, MAX_MERGE_TREE_STDOUT_BYTES));
        })
        .map_err(|_| MergeProbeError::GitFailed("reader_spawn_failed".into()))?;
    let h_err = thread::Builder::new()
        .name("fw-scope-mt-err".into())
        .spawn(move || {
            let _ = tx_err.send(read_bounded(stderr, MAX_MERGE_TREE_STDERR_BYTES));
        })
        .map_err(|_| MergeProbeError::GitFailed("reader_spawn_failed".into()))?;

    let deadline = Instant::now() + Duration::from_secs(MERGE_TREE_TIMEOUT_SECS);
    let status = loop {
        match child.try_wait_exited() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    drop(child);
                    let _ = h_out.join();
                    let _ = h_err.join();
                    return Err(MergeProbeError::GitTimedOut);
                }
                thread::sleep(Duration::from_millis(MERGE_TREE_POLL_INTERVAL_MS));
            }
            Err(_) => {
                drop(child);
                let _ = h_out.join();
                let _ = h_err.join();
                return Err(MergeProbeError::GitFailed("wait_failed".into()));
            }
        }
    };
    drop(child);
    let _ = h_out.join();
    let _ = h_err.join();
    let out_bytes = match rx_out.try_recv() {
        Ok(Ok(bytes)) => bytes,
        _ => Vec::new(),
    };
    let stderr = match rx_err.try_recv() {
        Ok(Ok(bytes)) => bytes,
        _ => Vec::new(),
    };
    Ok(GitCommandOutput {
        code: status.code(),
        stdout: out_bytes,
        stderr,
    })
}

/// Non-mutating `git merge-base` helper for resolving a merge base when only two branch/commit refs are stored.
pub(super) fn resolve_merge_base(
    repo_path: &Path,
    head_a: &str,
    head_b: &str,
) -> std::result::Result<String, MergeProbeError> {
    let head_a = validate_git_ref(head_a)?;
    let head_b = validate_git_ref(head_b)?;
    let output = run_git_readonly(repo_path, &["merge-base", "--", head_a, head_b])?;
    if output.code != Some(0) {
        let msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(MergeProbeError::GitFailed(if msg.is_empty() {
            "merge_base_failed".into()
        } else {
            msg
        }));
    }
    let line = String::from_utf8_lossy(&output.stdout);
    valid_hex_oid(line.lines().next().unwrap_or(""))
        .ok_or_else(|| MergeProbeError::GitFailed("invalid_merge_base_oid".into()))
}

/// Non-mutating `git merge-tree --write-tree --merge-base=<base> <head_a> <head_b>` pre-dispatch
/// conflict probe. Conflicted paths are classified via `policy`; collisions restricted to
/// `generated_artifacts` return `MergeTreeProbe::GeneratedOnly` and are allowed through admission.
pub(super) fn probe_merge_tree_conflicts(
    repo_path: &Path,
    base: &str,
    head_a: &str,
    head_b: &str,
    policy: &ConflictPolicy,
) -> std::result::Result<MergeTreeProbe, MergeProbeError> {
    let base = validate_git_ref(base)?;
    let head_a = validate_git_ref(head_a)?;
    let head_b = validate_git_ref(head_b)?;
    let merge_base_arg = format!("--merge-base={base}");
    let output = run_git_readonly(
        repo_path,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            &merge_base_arg,
            "--",
            head_a,
            head_b,
        ],
    )?;

    let mut fields = output.stdout.split(|&b| b == 0);
    let first_field = fields.next().map(|raw| String::from_utf8_lossy(raw).into_owned());
    match output.code {
        Some(0) => {
            let tree_oid = first_field
                .as_deref()
                .and_then(valid_hex_oid)
                .ok_or_else(|| MergeProbeError::GitFailed("invalid_tree_oid".into()))?;
            Ok(MergeTreeProbe::Clean { tree_oid })
        }
        Some(1) => {
            let tree_oid = first_field
                .as_deref()
                .and_then(valid_hex_oid)
                .ok_or_else(|| {
                    let msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                    MergeProbeError::GitFailed(if msg.is_empty() {
                        "merge_tree_invalid_conflict_output".into()
                    } else {
                        msg
                    })
                })?;
            let mut blocking_map: BTreeMap<String, PathClass> = BTreeMap::new();
            let mut generated_paths: Vec<String> = Vec::new();
            for raw_path in fields {
                if raw_path.is_empty() {
                    break;
                }
                let path = String::from_utf8_lossy(raw_path).into_owned();
                let class = policy.classify(&path);
                if class.is_blocking() {
                    blocking_map.insert(path, class);
                } else if !generated_paths.contains(&path) {
                    generated_paths.push(path);
                }
            }
            generated_paths.sort();
            if blocking_map.is_empty() {
                Ok(MergeTreeProbe::GeneratedOnly {
                    tree_oid,
                    generated_paths,
                })
            } else {
                let blocking = blocking_map
                    .into_iter()
                    .map(|(path, class)| ConflictEntry { path, class })
                    .collect();
                Ok(MergeTreeProbe::Conflict {
                    tree_oid,
                    blocking,
                    generated_paths,
                })
            }
        }
        other => {
            let msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let detail = if msg.is_empty() {
                format!(
                    "merge_tree_exit_{}",
                    other.map_or_else(|| "signal".to_owned(), |c| c.to_string())
                )
            } else {
                msg
            };
            Err(MergeProbeError::GitFailed(detail))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge_train::test_repo::{TempDir, commit_branch_change, init_base_repo, run_git};
    use std::path::PathBuf;

    fn scope(paths: &[&str]) -> Vec<String> {
        normalize(&paths.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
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
    fn repo_conflict_policy_loads_and_matches_embedded_classification() {
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let disk_policy = ConflictPolicy::load_from_path(&repo_root.join(CONFLICT_POLICY_REL_PATH))
            .expect("tools/conflict_policy.json should load cleanly");
        let embedded = ConflictPolicy::embedded_default();
        assert_eq!(disk_policy.generated_artifacts, embedded.generated_artifacts);
        assert_eq!(disk_policy.implicit_hub_locks, embedded.implicit_hub_locks);

        // Missing file falls back cleanly to embedded policy.
        let empty_dir = TempDir::new().unwrap();
        let fallback = ConflictPolicy::load_from_repo(empty_dir.path());
        assert_eq!(fallback, embedded);

        for generated in [
            "docs/ARCHITECTURE_MAP.md",
            "docs/FEATURE_CATALOG.md",
            "docs/openapi.v1.json",
            "desktop/src/generated/v1-contract.ts",
            "desktop/src/generated/nested/client.ts",
            "mobile/src/generated/v1-client.ts",
            "web/assets/generated/v1-routes.js",
        ] {
            assert_eq!(disk_policy.classify(generated), PathClass::GeneratedArtifact, "{generated}");
        }
        for hub in [
            "rust/Cargo.toml",
            "rust/Cargo.lock",
            "rust/crates/fw-daemon/src/lib.rs",
            "rust/crates/fw-core/src/lib.rs",
            "rust/crates/fw-contract/src/lib.rs",
        ] {
            assert_eq!(disk_policy.classify(hub), PathClass::ImplicitHubLock, "{hub}");
        }
        for hard in [
            "docs",
            "docs/ARCHITECTURE.md",
            "rust/crates/fw-daemon/src/backlog/file_scope.rs",
            "desktop/src/App.tsx",
        ] {
            assert_eq!(disk_policy.classify(hard), PathClass::HardSource, "{hard}");
        }
    }

    #[test]
    fn generated_artifacts_do_not_block_disjoint_scopes_while_hubs_and_source_do() {
        let policy = ConflictPolicy::embedded_default();
        let a = scope(&["rust/crates/fw-daemon/src/a.rs", "docs/ARCHITECTURE_MAP.md", "desktop/src/generated/v1-client.ts"]);
        let b = scope(&["rust/crates/fw-daemon/src/b.rs", "docs/ARCHITECTURE_MAP.md", "desktop/src/generated/v1-client.ts"]);
        assert!(find_conflicts_with_policy(&a, &b, &policy).is_empty());
        assert!(!overlap(&a, &b));

        let hub_a = scope(&["rust/crates/fw-daemon/src/a.rs", "rust/Cargo.toml"]);
        let hub_b = scope(&["rust/crates/fw-daemon/src/b.rs", "rust/Cargo.toml"]);
        assert_eq!(
            find_conflicts_with_policy(&hub_a, &hub_b, &policy),
            vec![ConflictEntry {
                path: "rust/Cargo.toml".into(),
                class: PathClass::ImplicitHubLock,
            }]
        );
    }

    #[test]
    fn merge_tree_probe_allows_generated_only_conflicts_and_blocks_hard_source_without_mutating_repo() {
        let dir = TempDir::new().unwrap();
        let _initial = init_base_repo(dir.path());
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs/ARCHITECTURE_MAP.md"), "base-map\n").unwrap();
        std::fs::create_dir_all(dir.path().join("rust")).unwrap();
        std::fs::write(dir.path().join("rust/Cargo.toml"), "base-cargo\n").unwrap();
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-m", "add policy targets"]);
        let base = run_git(dir.path(), &["rev-parse", "HEAD"]);

        // Two branches colliding ONLY on docs/ARCHITECTURE_MAP.md.
        let gen_a = commit_branch_change(dir.path(), &base, "gen-a", "docs/ARCHITECTURE_MAP.md", "map-a\n");
        let gen_b = commit_branch_change(dir.path(), &base, "gen-b", "docs/ARCHITECTURE_MAP.md", "map-b\n");
        let policy = ConflictPolicy::embedded_default();

        let head_before = run_git(dir.path(), &["rev-parse", "HEAD"]);
        let status_before = run_git(dir.path(), &["status", "--porcelain"]);

        let gen_probe = probe_merge_tree_conflicts(dir.path(), &base, &gen_a, &gen_b, &policy).unwrap();
        match gen_probe {
            MergeTreeProbe::GeneratedOnly { generated_paths, .. } => {
                assert_eq!(generated_paths, vec!["docs/ARCHITECTURE_MAP.md".to_owned()]);
            }
            other => panic!("expected GeneratedOnly, got {other:?}"),
        }

        // Two branches colliding on hard source (shared.txt).
        let hard_a = commit_branch_change(dir.path(), &base, "hard-a", "shared.txt", "alpha\n");
        let hard_b = commit_branch_change(dir.path(), &base, "hard-b", "shared.txt", "beta\n");
        let hard_probe = probe_merge_tree_conflicts(dir.path(), &base, &hard_a, &hard_b, &policy).unwrap();
        match hard_probe {
            MergeTreeProbe::Conflict { blocking, .. } => {
                assert_eq!(
                    blocking,
                    vec![ConflictEntry {
                        path: "shared.txt".into(),
                        class: PathClass::HardSource,
                    }]
                );
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // Two branches colliding on an implicit hub lock (rust/Cargo.toml).
        let hub_a = commit_branch_change(dir.path(), &base, "hub-a", "rust/Cargo.toml", "v1\n");
        let hub_b = commit_branch_change(dir.path(), &base, "hub-b", "rust/Cargo.toml", "v2\n");
        let hub_probe = probe_merge_tree_conflicts(dir.path(), &base, &hub_a, &hub_b, &policy).unwrap();
        match hub_probe {
            MergeTreeProbe::Conflict { blocking, .. } => {
                assert_eq!(
                    blocking,
                    vec![ConflictEntry {
                        path: "rust/Cargo.toml".into(),
                        class: PathClass::ImplicitHubLock,
                    }]
                );
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // Clean disjoint branches.
        let clean_a = commit_branch_change(dir.path(), &base, "clean-a", "only_a.rs", "fn a() {}\n");
        let clean_b = commit_branch_change(dir.path(), &base, "clean-b", "only_b.rs", "fn b() {}\n");
        assert!(matches!(
            probe_merge_tree_conflicts(dir.path(), &base, &clean_a, &clean_b, &policy).unwrap(),
            MergeTreeProbe::Clean { .. }
        ));

        // Repo state is completely untouched.
        assert_eq!(run_git(dir.path(), &["rev-parse", "HEAD"]), head_before);
        assert_eq!(run_git(dir.path(), &["status", "--porcelain"]), status_before);
        assert_eq!(validate_git_ref("--upload-pack=bad"), Err(MergeProbeError::InvalidRef));
    }
}
