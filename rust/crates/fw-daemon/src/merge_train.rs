//! Non-mutating Rollup Merge Train planner and bisection builder (v0.7.0 F4.4–F4.5).
//!
//! # Safety invariants
//! - Uses `git merge-tree --write-tree` and `git commit-tree` exclusively so no working
//!   checkout, index, or branch ref is ever mutated during planning or rollup verification.
//! - **Merge prohibition**: NO code path in the daemon or the CLI may EVER invoke
//!   `gh pr merge` or `neon_merge.py` without `--dry-run`. Enforced by an automated test
//!   scanning the production source of both crates.
#![forbid(unsafe_code)]

mod bisect;
pub mod build;
mod generated;
mod mwis;
pub mod plan;
mod probe;
pub(crate) mod routes;

pub use build::{CheckFailure, MAX_BISECT_ROUNDS, TrainBuildReport, build_rollup};
pub use generated::RegenerationStep;
pub use plan::{TrainPlanReport, plan_train};
pub use probe::{TouchKind, TouchedPath};

use fw_meters::ChildGuard;
use std::{
    collections::BTreeSet,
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
/// Exit code of `git diff-tree --check` when it found a problem.
const DIFF_CHECK_FOUND_EXIT: i32 = 2;
/// `--check` also reports whitespace, which would drop PRs over CRLF or trailing spaces.
const WHITESPACE_RULES_OFF: &str = "core.whitespace=-blank-at-eol,-blank-at-eof,\
    -space-before-tab,-indent-with-non-tab,-tab-in-indent";
/// An empty global config, so personal Git settings cannot change a result.
const NO_GLOBAL_CONFIG: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };
/// Git's own wording, stable because the child runs with `LC_ALL=C`.
const MARKER_FOUND: &str = "leftover conflict marker";

/// Outcome of a non-mutating `git merge-tree --write-tree` probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeTreeOutcome {
    Clean { tree_oid: String },
    /// Only files a generator rebuilds collided. `tree_oid` is a complete tree without
    /// conflict markers whose `generated_paths` hold stale text until they are regenerated.
    GeneratedOnly { tree_oid: String, generated_paths: BTreeSet<String> },
    Conflict { detail: String, paths: BTreeSet<String> },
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

    /// Paths that differ between `base` and `commit`. `None` when the list is too long to
    /// read in full, which callers must treat as "could touch anything".
    fn touched_paths(
        &self,
        repo_path: &Path,
        base: &str,
        commit: &str,
    ) -> Result<Option<Vec<TouchedPath>>, MergeTrainError>;
}

struct GitOutput {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
    stdout_truncated: bool,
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
        // Inherited repository, index and config overrides must not redirect a probe.
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().to_ascii_uppercase().starts_with("GIT_") {
                cmd.env_remove(key);
            }
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", NO_GLOBAL_CONFIG)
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

    fn run_git(&self, mut cmd: Command) -> Result<GitOutput, MergeTrainError> {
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
        // Output that could not be read counts as cut off, never as complete.
        let (out_bytes, stdout_truncated) = rx_out
            .try_recv()
            .ok()
            .and_then(Result::ok)
            .unwrap_or_else(|| (Vec::new(), true));
        let (err_bytes, _) = rx_err
            .try_recv()
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        Ok(GitOutput {
            code: status.code(),
            stdout: out_bytes,
            stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
            stdout_truncated,
        })
    }

    /// The first conflict marker `commit` adds on top of `base`, as `path:line: ...`.
    /// Whitespace problems, which `git diff-tree --check` also lists, are not reported. If
    /// they fill the output before a marker shows up, the answer is an error, not "clean".
    pub(crate) fn conflict_markers(
        &self,
        repo_path: &Path,
        base: &str,
        commit: &str,
    ) -> Result<Option<String>, MergeTrainError> {
        let (base, commit) = (normalize_oid(base)?, normalize_oid(commit)?);
        let mut cmd = Self::base_command(repo_path)?;
        cmd.args(["-c", WHITESPACE_RULES_OFF])
            .args(["diff-tree", "-r", "--check", "--no-ext-diff", "--no-textconv"])
            .args([&base, &commit])
            .arg("--");
        let out = self.run_git(cmd)?;
        match out.code {
            Some(0) => Ok(None),
            Some(DIFF_CHECK_FOUND_EXIT) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let marker = stdout.lines().find(|line| line.contains(MARKER_FOUND));
                if marker.is_none() && out.stdout_truncated {
                    return Err(MergeTrainError::GitFailed("diff_tree_output_truncated".into()));
                }
                Ok(marker.map(str::to_owned))
            }
            other => Err(unexpected_exit("diff_tree", other, &out.stdout, &out.stderr)),
        }
    }

    fn merge_tree_command(
        repo_path: &Path,
        left: &str,
        right: &str,
        merge_base: Option<&str>,
        option: Option<&str>,
    ) -> Result<Command, MergeTrainError> {
        let mut cmd = Self::base_command(repo_path)?;
        cmd.args(["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z"]);
        if let Some(option) = option {
            cmd.args(["-X", option]);
        }
        if let Some(base) = merge_base {
            cmd.arg(format!("--merge-base={}", normalize_oid(base)?));
        }
        cmd.arg("--").args([left, right]);
        Ok(cmd)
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
        let out = self
            .run_git(Self::merge_tree_command(repo_path, &left, &right, merge_base, None)?)?;
        let outcome = merge_result(&out)?;
        if let MergeTreeOutcome::Conflict { paths, .. } = &outcome
            && !paths.is_empty()
            && paths.iter().all(|path| generated::is_generated(path))
        {
            // Keep the left text only if Git resolves every generated collision.
            let cmd = Self::merge_tree_command(repo_path, &left, &right, merge_base, Some("ours"))?;
            if let MergeTreeOutcome::Clean { tree_oid } = merge_result(&self.run_git(cmd)?)? {
                return Ok(MergeTreeOutcome::GeneratedOnly { tree_oid, generated_paths: paths.clone() });
            }
        }
        Ok(outcome)
    }

    fn touched_paths(
        &self,
        repo_path: &Path,
        base: &str,
        commit: &str,
    ) -> Result<Option<Vec<TouchedPath>>, MergeTrainError> {
        let (base, commit) = (normalize_oid(base)?, normalize_oid(commit)?);
        if !repo_path.is_dir() {
            return Err(MergeTrainError::InvalidInput("invalid_repo_path"));
        }
        let deadline = Instant::now() + self.timeout;
        // Missing or unsupported objects must trigger a real merge probe.
        Ok(fw_core::git_read::Repository::open(repo_path)
            .and_then(|repo| repo.name_status(&base, &commit, MAX_STDOUT_BYTES, deadline))
            .and_then(|raw| probe::parse_name_status(&raw)))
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

        let out = self.run_git(cmd)?;
        if out.code != Some(0) {
            return Err(MergeTrainError::GitFailed("commit_tree_failed".into()));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let commit_oid = stdout.lines().next().unwrap_or_default();
        normalize_oid(commit_oid)
            .map_err(|_| MergeTrainError::GitFailed("invalid_commit_oid".into()))
    }
}

/// With --name-only --no-messages -z the entire answer is an OID followed by
/// unquoted path records. Never infer paths or missing objects from prose in a filename.
fn merge_result(out: &GitOutput) -> Result<MergeTreeOutcome, MergeTrainError> {
    // Git also uses exit 1 with no tree when a head is missing.
    if out.code == Some(1) && let Some(missing) = detect_missing_object("", &out.stderr) {
        return Err(MergeTrainError::MissingObject(missing));
    }
    if !matches!(out.code, Some(0 | 1)) {
        return Err(unexpected_exit("merge_tree", out.code, &out.stdout, &out.stderr));
    }
    let invalid = || MergeTrainError::GitFailed("invalid_merge_tree_output".into());
    let (oid, records) = out.stdout.split_at_checked(FULL_SHA_LEN).ok_or_else(invalid)?;
    let tree_oid = normalize_oid(std::str::from_utf8(oid).map_err(|_| invalid())?)
        .map_err(|_| invalid())?;
    let records = records.strip_prefix(&[0]).ok_or_else(invalid)?;
    if out.code == Some(0) {
        if out.stdout_truncated || !records.is_empty() {
            return Err(invalid());
        }
        return Ok(MergeTreeOutcome::Clean { tree_oid });
    }
    // A directory rename split may have no unmerged entries. A bounded read can
    // also end mid-path or mid-codepoint. Neither proves a generated-only conflict.
    if out.stdout_truncated || records.is_empty() {
        return Ok(MergeTreeOutcome::Conflict {
            detail: "Merge conflict without a complete path list".into(),
            paths: BTreeSet::new(),
        });
    }
    let records = std::str::from_utf8(records).map_err(|_| invalid())?;
    let paths: BTreeSet<_> = records.strip_suffix('\0').ok_or_else(invalid)?
        .split('\0').map(str::to_owned).collect();
    if paths.contains("") {
        return Err(invalid());
    }
    let detail = format!("Merge conflict in {}", paths.first().expect("nonempty paths"))
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CONFLICT_DETAIL_CHARS)
        .collect();
    Ok(MergeTreeOutcome::Conflict { detail, paths })
}

fn unexpected_exit(
    command: &str,
    code: Option<i32>,
    stdout: &[u8],
    stderr: &str,
) -> MergeTrainError {
    if let Some(missing) = detect_missing_object(&String::from_utf8_lossy(stdout), stderr) {
        return MergeTrainError::MissingObject(missing);
    }
    let code = code.map_or_else(|| "signal".to_owned(), |c| c.to_string());
    MergeTrainError::GitFailed(format!("{command}_exit_{code}"))
}

/// Read to the end but keep at most `max_bytes`. The flag says whether bytes were discarded.
fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(out.len());
                truncated |= n > remaining;
                out.extend_from_slice(&chunk[..n.min(remaining)]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok((out, truncated))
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
mod tests;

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

    fn is_test_file(path: &Path) -> bool {
        path.components().any(|part| part.as_os_str() == "tests")
            || path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem == "tests" || stem.ends_with("_tests"))
    }

    /// Why this production source could merge a PR, if it could. Whitespace is ignored so a
    /// wrapped argument list still matches.
    fn merge_invocation(source: &str) -> Option<&'static str> {
        let code: String = production_lines(source)
            .into_iter()
            .flat_map(|(_, line)| line.chars())
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        let helper = concat!("neon_", "merge.py");
        let unguarded_helper = code
            .match_indices(helper)
            .any(|(at, _)| !code[at + helper.len()..].starts_with("--dry-run"));
        [
            (code.contains(concat!("ghpr", "merge")), "shell-style gh merge"),
            (code.contains(concat!("\"pr\",", "\"merge\"")), "argv-style gh merge"),
            (code.contains(concat!("merge", "pullrequest")), "GraphQL merge"),
            (code.contains(concat!("enablepullrequest", "automerge")), "GraphQL auto-merge"),
            (unguarded_helper, "merge helper without --dry-run"),
        ]
        .into_iter()
        .find_map(|(found, why)| found.then_some(why))
    }

    #[test]
    fn merge_invocation_scan_catches_every_form() {
        let gh = ["gh pr ", "merge 5"].concat();
        let helper = ["neon_", "merge.py"].concat();
        for bad in [
            format!("sh(\"{gh}\");"),
            ["run(&[\"pr\",\n    \"mer", "ge\", &url]);"].concat(),
            ["query(\"mutation { mergePull", "Request }\");"].concat(),
            format!("python(\"{helper} 5 --base dev\");"),
            format!("python(\"{helper} --dry-run\"); python(\"{helper} 5\");"),
        ] {
            assert!(merge_invocation(&bad).is_some(), "{bad}");
        }
        for fine in [
            format!("// {gh}\nrun(&[\"pr\", \"view\"]);"),
            format!("python(\"{helper} --dry-run 5\");"),
        ] {
            assert_eq!(merge_invocation(&fine), None, "{fine}");
        }
    }

    #[test]
    fn hard_safety_invariant_no_merge_invocation_in_ci_heal_or_merge_train() {
        let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let cli_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fw-cli/src");
        let mut files = Vec::new();
        collect_rs_files(&src_root, &mut files);
        collect_rs_files(&cli_root, &mut files);
        files.retain(|path| !is_test_file(path));
        for required in [
            "ci_heal.rs",
            "merge_train.rs",
            "merge_train/build.rs",
            "merge_train/routes.rs",
            "pr_watch.rs",
            "pr_watch/gh.rs",
            "pr_watch/heal.rs",
            "http/preflighted_dispatch.rs",
        ] {
            assert!(files.contains(&src_root.join(required)), "{required} was not scanned");
        }
        assert!(files.contains(&cli_root.join("ops.rs")), "the CLI was not scanned");

        // `ci_heal` and `merge_train` may not start `gh` or Python at all.
        let sealed = [src_root.join("ci_heal"), src_root.join("merge_train")];
        for path in files {
            let content = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            // classify.rs holds the forbidden phrases as prompt-injection denylist literals.
            if !path.ends_with("ci_heal/classify.rs") {
                assert_eq!(merge_invocation(&content), None, "{}", path.display());
            }
            if !sealed.iter().any(|root| path.starts_with(root) || path == root.with_extension("rs"))
            {
                continue;
            }
            for (line_no, line) in production_lines(&content) {
                let lower = line.to_ascii_lowercase();
                assert!(
                    !lower.contains("command::new(\"gh")
                        && !lower.contains("command::new(\"python")
                        && !lower.contains("child_env::command(\"gh")
                        && !lower.contains("child_env::command(\"python"),
                    "forbidden subprocess spawn in {}:{line_no}: {line}",
                    path.display(),
                );
            }
        }
    }
}
