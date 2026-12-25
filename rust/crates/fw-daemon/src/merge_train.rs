//! Non-mutating Rollup Merge Train planner and bisection builder (v0.7.0 F4.4–F4.5).
//!
//! # Safety invariants
//! - Uses `git merge-tree --write-tree` and `git commit-tree` exclusively so no working
//!   checkout, index, or branch ref is ever mutated during planning or rollup verification.
//! - **Merge prohibition**: NO code path in `ci_heal` or `merge_train` may EVER invoke
//!   `gh pr merge` or `neon_merge.py` without `--dry-run`. Enforced by an automated test
//!   scanning all source files in both modules.
#![forbid(unsafe_code)]

pub mod build;
pub mod plan;

pub use build::{MAX_BISECT_ROUNDS, build_rollup};
pub use plan::plan_train;

use fw_meters::ChildGuard;
use std::{
    fmt,
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// Maximum candidate slices admitted into a single merge train plan.
pub const MAX_TRAIN_SLICES: usize = 30;
const FULL_SHA_LEN: usize = 40;
const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(15);
const GIT_POLL_INTERVAL: Duration = Duration::from_millis(15);
const MAX_STDOUT_BYTES: usize = 64 * 1024;
const MAX_STDERR_BYTES: usize = 16 * 1024;
const MAX_CONFLICT_DETAIL_CHARS: usize = 240;

/// Outcome of a non-mutating `git merge-tree --write-tree` probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeTreeOutcome {
    Clean { tree_oid: String },
    Conflict { detail: String },
}

/// Errors produced by merge train planning or building.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeTrainError {
    InvalidInput(&'static str),
    MissingObject(String),
    GitUnavailable,
    GitTimedOut,
    GitFailed(String),
}

impl fmt::Display for MergeTrainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(code) => write!(f, "invalid_input:{code}"),
            Self::MissingObject(detail) => write!(f, "missing_object:{detail}"),
            Self::GitUnavailable => write!(f, "git_unavailable"),
            Self::GitTimedOut => write!(f, "git_timed_out"),
            Self::GitFailed(detail) => write!(f, "git_failed:{detail}"),
        }
    }
}

impl std::error::Error for MergeTrainError {}

/// Non-mutating Git object-store operations required by the merge train planner & builder.
pub trait GitMergeTreeOps: Send + Sync {
    /// Run `git merge-tree --write-tree [--merge-base <base>] <left> <right>`.
    fn merge_tree(
        &self,
        repo_path: &Path,
        left: &str,
        right: &str,
        merge_base: Option<&str>,
    ) -> Result<MergeTreeOutcome, MergeTrainError>;

    /// Run `git commit-tree <tree_oid> -p <p1> [-p <p2> ...] -m <message>` to create an
    /// unreferenced virtual commit object without touching HEAD, index, or any branch ref.
    fn commit_tree(
        &self,
        repo_path: &Path,
        tree_oid: &str,
        parents: &[&str],
        message: &str,
    ) -> Result<String, MergeTrainError>;
}

/// Validate a 40-character hexadecimal Git object ID and normalize to lowercase.
pub(crate) fn normalize_oid(oid: &str) -> Result<String, MergeTrainError> {
    let trimmed = oid.trim();
    if trimmed.len() != FULL_SHA_LEN || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(MergeTrainError::InvalidInput("invalid_oid"));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Production shell-free Git runner backed by `git merge-tree --write-tree` and `git commit-tree`.
#[derive(Debug, Clone)]
pub struct SystemGitMergeTree {
    timeout: Duration,
}

impl Default for SystemGitMergeTree {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_GIT_TIMEOUT,
        }
    }
}

impl SystemGitMergeTree {
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    fn base_command(repo_path: &Path) -> Result<Command, MergeTrainError> {
        if !repo_path.is_dir() {
            return Err(MergeTrainError::InvalidInput("invalid_repo_path"));
        }
        let mut cmd = fw_core::child_env::command("git", fw_core::child_env::Child::Tool);
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_AUTHOR_NAME", "orbis-merge-train")
            .env("GIT_AUTHOR_EMAIL", "merge-train@example.com")
            .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z")
            .env("GIT_COMMITTER_NAME", "orbis-merge-train")
            .env("GIT_COMMITTER_EMAIL", "merge-train@example.com")
            .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
            .arg("-C")
            .arg(repo_path)
            .arg("--no-replace-objects")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Ok(cmd)
    }

    fn run_git(&self, mut cmd: Command) -> Result<(Option<i32>, String, String), MergeTrainError> {
        let mut child = ChildGuard::spawn_in_tree(&mut cmd).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                MergeTrainError::GitUnavailable
            } else {
                MergeTrainError::GitFailed("spawn_failed".into())
            }
        })?;
        let stdout = child
            .child_mut()
            .stdout
            .take()
            .ok_or_else(|| MergeTrainError::GitFailed("missing_stdout".into()))?;
        let stderr = child
            .child_mut()
            .stderr
            .take()
            .ok_or_else(|| MergeTrainError::GitFailed("missing_stderr".into()))?;

        let (tx_out, rx_out) = mpsc::sync_channel(1);
        let (tx_err, rx_err) = mpsc::sync_channel(1);
        let h_out = thread::Builder::new()
            .name("fw-mt-stdout".into())
            .spawn(move || {
                let _ = tx_out.send(read_bounded(stdout, MAX_STDOUT_BYTES));
            })
            .map_err(|_| MergeTrainError::GitFailed("reader_spawn_failed".into()))?;
        let h_err = thread::Builder::new()
            .name("fw-mt-stderr".into())
            .spawn(move || {
                let _ = tx_err.send(read_bounded(stderr, MAX_STDERR_BYTES));
            })
            .map_err(|_| MergeTrainError::GitFailed("reader_spawn_failed".into()))?;

        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait_exited() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        drop(child);
                        let _ = h_out.join();
                        let _ = h_err.join();
                        return Err(MergeTrainError::GitTimedOut);
                    }
                    thread::sleep(GIT_POLL_INTERVAL);
                }
                Err(_) => {
                    drop(child);
                    let _ = h_out.join();
                    let _ = h_err.join();
                    return Err(MergeTrainError::GitFailed("wait_failed".into()));
                }
            }
        };
        drop(child);
        let _ = h_out.join();
        let _ = h_err.join();
        let out_bytes = rx_out
            .try_recv()
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let err_bytes = rx_err
            .try_recv()
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        Ok((
            status.code(),
            String::from_utf8_lossy(&out_bytes).into_owned(),
            String::from_utf8_lossy(&err_bytes).into_owned(),
        ))
    }
}

impl GitMergeTreeOps for SystemGitMergeTree {
    fn merge_tree(
        &self,
        repo_path: &Path,
        left: &str,
        right: &str,
        merge_base: Option<&str>,
    ) -> Result<MergeTreeOutcome, MergeTrainError> {
        let left = normalize_oid(left)?;
        let right = normalize_oid(right)?;
        let mut cmd = Self::base_command(repo_path)?;
        cmd.arg("merge-tree").arg("--write-tree");
        if let Some(base) = merge_base {
            let base = normalize_oid(base)?;
            cmd.arg(format!("--merge-base={base}"));
        }
        cmd.arg("--").arg(&left).arg(&right);

        let (code, stdout, stderr) = self.run_git(cmd)?;
        match code {
            Some(0) => {
                let first_line = stdout.lines().next().unwrap_or_default();
                let tree_oid = normalize_oid(first_line)
                    .map_err(|_| MergeTrainError::GitFailed("invalid_tree_oid".into()))?;
                Ok(MergeTreeOutcome::Clean { tree_oid })
            }
            Some(1) => {
                if let Some(missing) = detect_missing_object(&stdout, &stderr) {
                    return Err(MergeTrainError::MissingObject(missing));
                }
                let first_line = stdout.lines().next().unwrap_or_default();
                if normalize_oid(first_line).is_err() {
                    return Err(MergeTrainError::GitFailed(summarize_conflict(
                        &stdout, &stderr,
                    )));
                }
                Ok(MergeTreeOutcome::Conflict {
                    detail: summarize_conflict(&stdout, &stderr),
                })
            }
            other => {
                if let Some(missing) = detect_missing_object(&stdout, &stderr) {
                    return Err(MergeTrainError::MissingObject(missing));
                }
                Err(MergeTrainError::GitFailed(format!(
                    "merge_tree_exit_{}",
                    other.map_or_else(|| "signal".to_owned(), |c| c.to_string())
                )))
            }
        }
    }

    fn commit_tree(
        &self,
        repo_path: &Path,
        tree_oid: &str,
        parents: &[&str],
        message: &str,
    ) -> Result<String, MergeTrainError> {
        let tree_oid = normalize_oid(tree_oid)?;
        if parents.is_empty() {
            return Err(MergeTrainError::InvalidInput("missing_parents"));
        }
        let mut cmd = Self::base_command(repo_path)?;
        cmd.arg("commit-tree").arg(&tree_oid);
        for parent in parents {
            let p = normalize_oid(parent)?;
            cmd.arg("-p").arg(p);
        }
        cmd.arg("-m").arg(message);

        let (code, stdout, _stderr) = self.run_git(cmd)?;
        if code != Some(0) {
            return Err(MergeTrainError::GitFailed("commit_tree_failed".into()));
        }
        let commit_oid = stdout.lines().next().unwrap_or_default();
        normalize_oid(commit_oid)
            .map_err(|_| MergeTrainError::GitFailed("invalid_commit_oid".into()))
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

fn detect_missing_object(stdout: &str, stderr: &str) -> Option<String> {
    const MISSING_MARKERS: &[&str] = &[
        "not something we can merge",
        "invalid object name",
        "not a valid object name",
        "unknown revision",
        "bad object",
        "ambiguous argument",
    ];
    stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            MISSING_MARKERS.iter().any(|m| lower.contains(m))
        })
        .map(|line| {
            line.chars()
                .filter(|c| !c.is_control())
                .take(MAX_CONFLICT_DETAIL_CHARS)
                .collect()
        })
}

fn summarize_conflict(stdout: &str, stderr: &str) -> String {
    let conflict_line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| line.starts_with("CONFLICT") || line.contains("CONFLICT ("))
        .or_else(|| stdout.lines().nth(1).map(str::trim))
        .unwrap_or("merge conflict detected");
    let cleaned: String = conflict_line
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CONFLICT_DETAIL_CHARS)
        .collect();
    if cleaned.is_empty() {
        "merge conflict detected".to_owned()
    } else {
        cleaned
    }
}

#[cfg(test)]
pub(crate) mod test_repo {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new() -> std::io::Result<Self> {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "fw-merge-train-test-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("GIT_AUTHOR_NAME", "Test User")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test User")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(args)
            .output()
            .expect("git command should execute");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    pub(crate) fn init_base_repo(dir: &Path) -> String {
        run_git(dir, &["init", "-b", "dev"]);
        std::fs::write(dir.join("README.md"), "base\n").unwrap();
        std::fs::write(dir.join("shared.txt"), "line1\nline2\nline3\n").unwrap();
        run_git(dir, &["add", "."]);
        run_git(dir, &["commit", "-m", "base commit"]);
        run_git(dir, &["rev-parse", "HEAD"])
    }

    pub(crate) fn commit_branch_change(
        dir: &Path,
        base_sha: &str,
        branch: &str,
        file: &str,
        content: &str,
    ) -> String {
        run_git(dir, &["checkout", "-B", branch, base_sha]);
        if let Some(parent) = dir.join(file).parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(dir.join(file), content).unwrap();
        run_git(dir, &["add", file]);
        run_git(dir, &["commit", "-m", &format!("change {file} on {branch}")]);
        let sha = run_git(dir, &["rev-parse", "HEAD"]);
        run_git(dir, &["checkout", "dev"]);
        sha
    }
}

#[cfg(test)]
mod safety_invariant_tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        if !dir.exists() {
            return;
        }
        for entry in fs::read_dir(dir).expect("read_dir should succeed") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    /// Return non-test, non-comment production lines from a Rust source file.
    fn production_lines(src: &str) -> Vec<(usize, &str)> {
        let mut out = Vec::new();
        let mut in_cfg_test = false;
        let mut brace_depth: usize = 0;
        let mut awaiting_test_block = false;

        for (idx, raw) in src.lines().enumerate() {
            let trimmed = raw.trim();
            if !in_cfg_test && trimmed.starts_with("#[cfg(test)]") {
                awaiting_test_block = true;
                continue;
            }
            if awaiting_test_block {
                if trimmed.contains('{') {
                    in_cfg_test = true;
                    awaiting_test_block = false;
                    brace_depth = trimmed.matches('{').count() - trimmed.matches('}').count();
                    if brace_depth == 0 {
                        in_cfg_test = false;
                    }
                } else if trimmed.ends_with(';') {
                    awaiting_test_block = false;
                }
                continue;
            }
            if in_cfg_test {
                brace_depth = brace_depth
                    .saturating_add(trimmed.matches('{').count())
                    .saturating_sub(trimmed.matches('}').count());
                if brace_depth == 0 {
                    in_cfg_test = false;
                }
                continue;
            }
            if trimmed.starts_with("//") {
                continue;
            }
            out.push((idx + 1, trimmed));
        }
        out
    }

    #[test]
    fn hard_safety_invariant_no_merge_invocation_in_ci_heal_or_merge_train() {
        let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src_root.join("ci_heal.rs"), src_root.join("merge_train.rs")];
        collect_rs_files(&src_root.join("ci_heal"), &mut files);
        collect_rs_files(&src_root.join("merge_train"), &mut files);
        assert!(
            files.len() >= 6,
            "expected ci_heal and merge_train source files, found {}",
            files.len()
        );

        let gh_merge = concat!("gh pr ", "merge");
        let neon_merge = concat!("neon_", "merge.py");

        for path in files {
            let content = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            let is_classify = path.ends_with("classify.rs");
            for (line_no, line) in production_lines(&content) {
                let lower = line.to_ascii_lowercase();
                // No production code in ci_heal or merge_train may ever spawn `gh` or `neon_merge`.
                assert!(
                    !lower.contains("command::new(\"gh")
                        && !lower.contains("command::new(\"python")
                        && !lower.contains("child_env::command(\"gh"),
                    "forbidden subprocess spawn in {}:{}: {}",
                    path.display(),
                    line_no,
                    line
                );
                // classify.rs holds prompt-injection denylist literals; no other production
                // file may contain raw `gh pr merge` or `neon_merge.py` without `--dry-run`.
                if !is_classify {
                    assert!(
                        !lower.contains(gh_merge),
                        "forbidden `{gh_merge}` reference in {}:{}: {}",
                        path.display(),
                        line_no,
                        line
                    );
                    if lower.contains(neon_merge) {
                        assert!(
                            lower.contains("--dry-run"),
                            "forbidden `{neon_merge}` without --dry-run in {}:{}: {}",
                            path.display(),
                            line_no,
                            line
                        );
                    }
                }
            }
        }
    }
}
