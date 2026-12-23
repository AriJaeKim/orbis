//! Pull-request and CI watch (`/v1/prs`).
//!
//! A watch follows one GitHub pull request through `gh pr view --json ...`. A bounded,
//! non-blocking background tick re-polls watched PRs and pushes a `pr_update` wake into the
//! shared [`WakeInbox`] for the watching thread when checks reach a terminal pass or fail,
//! when conflicts arise, when reviews change, or when the PR merges or closes (which also removes the watch).
//! Failed CI logs and failed-job reruns go through `gh run view --log-failed`,
//! `gh pr checks` and `gh run rerun --failed`. A missing or failing `gh` never panics
//! the daemon: requests answer `gh_unavailable`, background ticks run asynchronously
//! without blocking HTTP traffic, and synchronous `gh` requests are strictly bounded
//! by [`GH_TIMEOUT`] and [`MAX_REQUEST_GH_BUDGET`].
#![forbid(unsafe_code)]

use crate::pr_links::{self, PrLink};
use crate::wake_inbox::{KIND_PR_UPDATE, WakeInbox};
use chrono::{DateTime, Utc};
use fw_core::storage::VerifiedDir;
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read},
    path::Path,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Maximum concurrent watches.
pub const MAX_WATCHES: usize = 64;
/// Maximum watches polled by one background tick (oldest poll first).
pub const MAX_POLLS_PER_TICK: usize = 16;
/// Default background poll interval.
pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(60);
/// Default, minimum and maximum bytes of CI log text returned per request.
pub const DEFAULT_LOG_BYTES: usize = 64 * 1024;
pub const MIN_LOG_BYTES: usize = 1024;
pub const MAX_LOG_BYTES: usize = 256 * 1024;
/// Maximum failed workflow runs fetched or rerun per request.
pub const MAX_RUNS_PER_REQUEST: usize = 3;

const STATE_FILE: &str = "pr_watches.json";
const STATE_VERSION: u32 = 1;
const MAX_STATE_BYTES: usize = 1024 * 1024;
const MAX_VIEW_BYTES: usize = 2 * 1024 * 1024;
const MAX_FAILED_CHECK_NAMES: usize = 20;
const GH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST_GH_BUDGET: Duration = Duration::from_secs(30);
const GH_POLL: Duration = Duration::from_millis(20);
const VIEW_FIELDS: &str = "number,title,state,isDraft,headRefOid,reviewDecision,latestReviews,mergeStateStatus,statusCheckRollup";

// ---------------------------------------------------------------------------------------
// PR references
// ---------------------------------------------------------------------------------------

/// A validated `https://<host>/<owner>/<repo>/pull/<number>` reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRef {
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PrRef {
    /// Canonical PR URL passed to `gh`.
    pub fn url(&self) -> String {
        format!(
            "https://{}/{}/{}/pull/{}",
            self.host, self.owner, self.repo, self.number
        )
    }

    /// `--repo` argument (`owner/repo`, host-qualified for GitHub Enterprise hosts).
    pub fn repo_arg(&self) -> String {
        if self.host == "github.com" {
            format!("{}/{}", self.owner, self.repo)
        } else {
            format!("{}/{}/{}", self.host, self.owner, self.repo)
        }
    }
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && host.contains('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 100
        && segment != "."
        && segment != ".."
        && !segment.starts_with('-')
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Parse a pull-request URL strictly. Query strings, fragments and one trailing view segment
/// (such as `/files` or `/checks`) are ignored.
pub fn parse_pr_url(url: &str) -> Result<PrRef, PrWatchError> {
    let invalid = || PrWatchError::new(400, "invalid_pr_url");
    if url.len() > 512 || url.chars().any(char::is_control) {
        return Err(invalid());
    }
    let url = url.trim_matches(' ');
    if url.is_empty() {
        return Err(invalid());
    }
    let rest = url.strip_prefix("https://").ok_or_else(invalid)?;
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let mut parts = rest.split('/');
    let host = parts.next().ok_or_else(invalid)?.to_ascii_lowercase();
    let owner = parts.next().ok_or_else(invalid)?;
    let repo = parts.next().ok_or_else(invalid)?;
    if parts.next() != Some("pull") {
        return Err(invalid());
    }
    let number = parts.next().ok_or_else(invalid)?;
    let tail: Vec<&str> = parts.filter(|p| !p.is_empty()).collect();
    if tail.len() > 1 || !valid_host(&host) || !valid_segment(owner) || !valid_segment(repo) {
        return Err(invalid());
    }
    if number.is_empty() || number.len() > 10 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let number: u64 = number.parse().map_err(|_| invalid())?;
    if number == 0 {
        return Err(invalid());
    }
    Ok(PrRef {
        host,
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        number,
    })
}

// ---------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------

/// HTTP-mappable PR watch error (status plus stable machine code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrWatchError {
    pub status: u16,
    pub code: &'static str,
}

impl PrWatchError {
    pub const fn new(status: u16, code: &'static str) -> Self {
        Self { status, code }
    }
}

impl std::fmt::Display for PrWatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.code, self.status)
    }
}

impl std::error::Error for PrWatchError {}

/// Failure talking to the `gh` CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhError {
    /// `gh` is not installed or could not be spawned.
    Unavailable,
    TimedOut,
    /// `gh` exited unsuccessfully; carries a short redacted reason.
    Failed(String),
    /// `gh` output was not the expected shape or exceeded its byte cap.
    InvalidOutput,
}

impl GhError {
    fn code(&self) -> &'static str {
        match self {
            Self::Unavailable => "gh_unavailable",
            Self::TimedOut => "gh_timeout",
            Self::Failed(_) => "gh_failed",
            Self::InvalidOutput => "gh_invalid_output",
        }
    }
}

impl From<GhError> for PrWatchError {
    fn from(err: GhError) -> Self {
        match err {
            GhError::Unavailable => Self::new(503, "gh_unavailable"),
            GhError::TimedOut => Self::new(504, "gh_timeout"),
            GhError::Failed(_) => Self::new(502, "gh_failed"),
            GhError::InvalidOutput => Self::new(502, "gh_invalid_output"),
        }
    }
}

// ---------------------------------------------------------------------------------------
// gh backend
// ---------------------------------------------------------------------------------------

/// Text output captured from a `gh` command (tail-truncated to the requested cap).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GhText {
    pub text: String,
    pub truncated: bool,
}

/// Mockable `gh` boundary.
pub trait GhBackend: Send + Sync {
    /// `gh pr view <url> --json ...`.
    fn pr_view(&self, pr: &PrRef) -> Result<Value, GhError>;
    /// `gh run view <run_id> --log-failed --repo <repo>` (tail of at most `max_bytes`).
    fn run_log_failed(&self, pr: &PrRef, run_id: u64, max_bytes: usize)
    -> Result<GhText, GhError>;
    /// `gh pr checks <url>` (tail of at most `max_bytes`).
    fn pr_checks(&self, pr: &PrRef, max_bytes: usize) -> Result<GhText, GhError>;
    /// `gh run rerun <run_id> --failed --repo <repo>`.
    fn rerun_failed(&self, pr: &PrRef, run_id: u64) -> Result<(), GhError>;
}

/// Real `gh` CLI backend with a per-call timeout.
#[derive(Debug, Clone)]
pub struct GhCli {
    timeout: Duration,
}

impl Default for GhCli {
    fn default() -> Self {
        Self {
            timeout: GH_TIMEOUT,
        }
    }
}

impl GhCli {
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

    /// Run `gh` with `args`, keeping the last `max_bytes` of stdout. Returns the exit
    /// success flag with the captured text. Stderr is discarded (it can carry tokens).
    fn run(&self, args: &[&str], max_bytes: usize) -> Result<(bool, GhText), GhError> {
        let program = if cfg!(windows) { "gh.exe" } else { "gh" };
        let mut command = fw_core::child_env::command(program, fw_core::child_env::Child::Github);
        command
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GH_DEBUG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = ChildGuard::spawn_in_tree(&mut command).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                GhError::Unavailable
            } else {
                GhError::Failed("spawn_failed".into())
            }
        })?;
        let stdout = child
            .child_mut()
            .stdout
            .take()
            .ok_or(GhError::Failed("missing_pipe".into()))?;
        let (send, recv) = mpsc::sync_channel(1);
        let reader = thread::Builder::new()
            .name("fw-pr-watch-gh".into())
            .spawn(move || {
                let _ = send.send(read_tail(stdout, max_bytes));
            })
            .map_err(|_| GhError::Failed("reader_spawn_failed".into()))?;
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait_exited() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(_) => return Err(GhError::Failed("wait_failed".into())),
            }
            if Instant::now() >= deadline {
                return Err(GhError::TimedOut);
            }
            thread::sleep(GH_POLL);
        };
        drop(child);
        let captured = recv
            .recv_timeout(
                deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(200)),
            )
            .map_err(|_| GhError::TimedOut)?
            .map_err(|_| GhError::InvalidOutput)?;
        let _ = reader.join();
        Ok((status.success(), captured))
    }
}

/// Drain `reader` fully (so the child never blocks on a full pipe) while keeping only the
/// last `max_bytes` bytes.
fn read_tail(mut reader: impl Read, max_bytes: usize) -> io::Result<GhText> {
    let mut kept: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut chunk = [0_u8; 8192];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        kept.extend_from_slice(&chunk[..n]);
        if kept.len() > max_bytes.saturating_mul(2).max(16 * 1024) {
            let cut = kept.len() - max_bytes;
            kept.drain(..cut);
            truncated = true;
        }
    }
    if kept.len() > max_bytes {
        let cut = kept.len() - max_bytes;
        kept.drain(..cut);
        truncated = true;
    }
    Ok(GhText {
        text: String::from_utf8_lossy(&kept).into_owned(),
        truncated,
    })
}

impl GhBackend for GhCli {
    fn pr_view(&self, pr: &PrRef) -> Result<Value, GhError> {
        let url = pr.url();
        let (ok, out) = self.run(
            &["pr", "view", &url, "--json", VIEW_FIELDS],
            MAX_VIEW_BYTES,
        )?;
        if !ok {
            return Err(GhError::Failed("pr_view_failed".into()));
        }
        if out.truncated {
            return Err(GhError::InvalidOutput);
        }
        let value: Value =
            serde_json::from_str(&out.text).map_err(|_| GhError::InvalidOutput)?;
        if !value.is_object() {
            return Err(GhError::InvalidOutput);
        }
        Ok(value)
    }

    fn run_log_failed(
        &self,
        pr: &PrRef,
        run_id: u64,
        max_bytes: usize,
    ) -> Result<GhText, GhError> {
        let run = run_id.to_string();
        let repo = pr.repo_arg();
        let (ok, out) = self.run(
            &["run", "view", &run, "--log-failed", "--repo", &repo],
            max_bytes,
        )?;
        if !ok {
            return Err(GhError::Failed("run_view_failed".into()));
        }
        Ok(out)
    }

    fn pr_checks(&self, pr: &PrRef, max_bytes: usize) -> Result<GhText, GhError> {
        let url = pr.url();
        // `gh pr checks` exits non-zero while checks fail or pend; the table is still
        // the answer, so only an empty result counts as a failure.
        let (_ok, out) = self.run(&["pr", "checks", &url], max_bytes)?;
        if out.text.trim().is_empty() {
            return Err(GhError::Failed("pr_checks_failed".into()));
        }
        Ok(out)
    }

    fn rerun_failed(&self, pr: &PrRef, run_id: u64) -> Result<(), GhError> {
        let run = run_id.to_string();
        let repo = pr.repo_arg();
        let (ok, _) = self.run(&["run", "rerun", &run, "--failed", "--repo", &repo], 4096)?;
        if ok {
            Ok(())
        } else {
            Err(GhError::Failed("run_rerun_failed".into()))
        }
    }
}

// ---------------------------------------------------------------------------------------
// Snapshots and transitions
// ---------------------------------------------------------------------------------------

/// PR lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrLifecycle {
    Open,
    Merged,
    Closed,
}

/// Aggregate CI state over every check run and status context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksOverall {
    /// No checks reported.
    None,
    Pending,
    Passing,
    Failing,
}

impl ChecksOverall {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Passing | Self::Failing)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecksSummary {
    pub total: u32,
    pub pending: u32,
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
    pub overall: ChecksOverall,
}

/// One observation of a watched PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSnapshot {
    pub number: u64,
    pub title: String,
    pub state: PrLifecycle,
    pub draft: bool,
    pub head_sha: String,
    pub review_decision: Option<String>,
    /// Sorted `login:STATE` pairs from `latestReviews`.
    pub reviews: Vec<String>,
    /// Older persisted watches establish a baseline on the first poll after upgrade.
    #[serde(default)]
    pub review_ids: Option<Vec<String>>,
    pub merge_state: Option<String>,
    pub checks: ChecksSummary,
    /// Names of failing checks (capped).
    pub failed_checks: Vec<String>,
    /// GitHub Actions run ids of failing check runs, deduplicated.
    pub failed_runs: Vec<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckClass {
    Pending,
    Passed,
    Failed,
    Skipped,
}

fn classify_check(item: &Value) -> CheckClass {
    let upper = |key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_uppercase()
    };
    let is_status_context = item.get("__typename").and_then(Value::as_str)
        == Some("StatusContext")
        || (item.get("context").is_some() && item.get("conclusion").is_none());
    if is_status_context {
        return match upper("state").as_str() {
            "SUCCESS" => CheckClass::Passed,
            "PENDING" | "EXPECTED" | "" => CheckClass::Pending,
            _ => CheckClass::Failed,
        };
    }
    if upper("status") != "COMPLETED" {
        return CheckClass::Pending;
    }
    match upper("conclusion").as_str() {
        "SUCCESS" => CheckClass::Passed,
        "NEUTRAL" | "SKIPPED" => CheckClass::Skipped,
        _ => CheckClass::Failed,
    }
}

/// Extract the Actions run id from a `.../actions/runs/<id>/...` URL.
pub fn run_id_from_url(url: &str) -> Option<u64> {
    let (_, after) = url.split_once("/actions/runs/")?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || digits.len() > 19 {
        return None;
    }
    digits.parse().ok().filter(|id| *id > 0)
}

/// Build a [`PrSnapshot`] from `gh pr view --json` output.
pub fn snapshot_from_view(view: &Value) -> Result<PrSnapshot, GhError> {
    let number = view
        .get("number")
        .and_then(Value::as_u64)
        .ok_or(GhError::InvalidOutput)?;
    let state = match view
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "OPEN" => PrLifecycle::Open,
        "MERGED" => PrLifecycle::Merged,
        "CLOSED" => PrLifecycle::Closed,
        _ => return Err(GhError::InvalidOutput),
    };
    let text = |key: &str| {
        view.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(256).collect::<String>())
    };
    let mut review_ids = Vec::new();
    let mut reviews: Vec<String> = view
        .get("latestReviews")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(100)
                .filter_map(|r| {
                    let login = r.pointer("/author/login").and_then(Value::as_str)?;
                    let state = r.get("state").and_then(Value::as_str)?;
                    // A reviewer can submit the same verdict twice.
                    if let Some(id) = r["id"].as_str().or_else(|| r["submittedAt"].as_str()) {
                        review_ids.push(id.chars().take(128).collect());
                    }
                    Some(format!("{login}:{state}"))
                })
                .collect()
        })
        .unwrap_or_default();
    review_ids.sort();
    reviews.sort();
    reviews.dedup();

    let mut checks = ChecksSummary {
        total: 0,
        pending: 0,
        passed: 0,
        failed: 0,
        skipped: 0,
        overall: ChecksOverall::None,
    };
    let mut failed_checks = Vec::new();
    let mut failed_runs = Vec::new();
    for item in view
        .get("statusCheckRollup")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(500)
    {
        checks.total += 1;
        match classify_check(item) {
            CheckClass::Pending => checks.pending += 1,
            CheckClass::Passed => checks.passed += 1,
            CheckClass::Skipped => checks.skipped += 1,
            CheckClass::Failed => {
                checks.failed += 1;
                let name = item
                    .get("name")
                    .or_else(|| item.get("context"))
                    .and_then(Value::as_str)
                    .unwrap_or("check");
                if failed_checks.len() < MAX_FAILED_CHECK_NAMES {
                    failed_checks.push(name.chars().take(128).collect());
                }
                if let Some(run_id) = item
                    .get("detailsUrl")
                    .or_else(|| item.get("targetUrl"))
                    .and_then(Value::as_str)
                    .and_then(run_id_from_url)
                    && !failed_runs.contains(&run_id)
                {
                    failed_runs.push(run_id);
                }
            }
        }
    }
    // Only a passed check proves green. No checks, or only skipped ones, is no baseline.
    checks.overall = if checks.total == 0 || checks.pending + checks.failed + checks.passed == 0 {
        ChecksOverall::None
    } else if checks.pending > 0 {
        ChecksOverall::Pending
    } else if checks.failed > 0 {
        ChecksOverall::Failing
    } else {
        ChecksOverall::Passing
    };

    Ok(PrSnapshot {
        number,
        title: text("title").unwrap_or_default(),
        state,
        draft: view
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        head_sha: text("headRefOid").unwrap_or_default(),
        review_decision: text("reviewDecision"),
        reviews,
        review_ids: Some(review_ids),
        merge_state: text("mergeStateStatus"),
        checks,
        failed_checks,
        failed_runs,
    })
}

/// A wake-worthy change between two observations of one PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrTransition {
    ChecksPassed,
    ChecksFailed,
    Conflict,
    ReviewChanged,
    Merged,
    Closed,
}

impl PrTransition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChecksPassed => "checks_passed",
            Self::ChecksFailed => "checks_failed",
            Self::Conflict => "conflict",
            Self::ReviewChanged => "review_changed",
            Self::Merged => "merged",
            Self::Closed => "closed",
        }
    }

    /// Merged and closed PRs stop being watched.
    pub fn ends_watch(self) -> bool {
        matches!(self, Self::Merged | Self::Closed)
    }
}

/// Wake-worthy transitions from `prev` to `next`. The first observation (`prev == None`)
/// only reports a PR that is already merged or closed.
pub fn diff(prev: Option<&PrSnapshot>, next: &PrSnapshot) -> Vec<PrTransition> {
    let mut out = Vec::new();
    let lifecycle = match next.state {
        PrLifecycle::Merged => Some(PrTransition::Merged),
        PrLifecycle::Closed => Some(PrTransition::Closed),
        PrLifecycle::Open => None,
    };
    let Some(prev) = prev else {
        out.extend(lifecycle);
        return out;
    };
    let overall = next.checks.overall;
    if overall.is_terminal()
        && (prev.checks.overall != overall || prev.head_sha != next.head_sha)
    {
        out.push(if overall == ChecksOverall::Passing {
            PrTransition::ChecksPassed
        } else {
            PrTransition::ChecksFailed
        });
    }
    if next.state == PrLifecycle::Open
        && next.merge_state.as_deref() == Some("DIRTY")
        && (prev.merge_state != next.merge_state || prev.head_sha != next.head_sha)
    {
        out.push(PrTransition::Conflict);
    }
    if prev.review_decision != next.review_decision
        || prev.reviews != next.reviews
        || (prev.review_ids.is_some() && prev.review_ids != next.review_ids)
    {
        out.push(PrTransition::ReviewChanged);
    }
    if prev.state != next.state {
        out.extend(lifecycle);
    }
    out
}

// ---------------------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------------------

/// One persisted PR watch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrWatch {
    pub id: String,
    pub pr: PrRef,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub last_polled_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_event: Option<PrTransition>,
    #[serde(default)]
    pub snapshot: Option<PrSnapshot>,
}

impl PrWatch {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "url": self.pr.url(),
            "repository": format!("{}/{}", self.pr.owner, self.pr.repo),
            "number": self.pr.number,
            "thread_id": self.thread_id,
            "created_at": self.created_at,
            "last_polled_at": self.last_polled_at,
            "last_error": self.last_error,
            "last_event": self.last_event,
            "snapshot": self.snapshot,
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedState {
    version: u32,
    watches: Vec<PrWatch>,
    /// Older binaries ignore this field and drop it on their next write.
    #[serde(default)]
    links: Vec<PrLink>,
}

/// In-memory mirror of [`PersistedState`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Live {
    watches: Vec<PrWatch>,
    links: Vec<PrLink>,
}

/// Outcome of one background tick (for logs and tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    pub polled: usize,
    pub errors: usize,
    pub wakes: usize,
    pub unwatched: usize,
}

/// Stable watch id for one (PR, thread) pair.
pub fn watch_id(pr: &PrRef, thread_id: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(pr.url().as_bytes());
    hasher.update(b"\n");
    hasher.update(thread_id.unwrap_or_default().as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("pr_{}", &digest[..12])
}

/// PR/CI watcher shared by the HTTP routes and the background tick.
pub struct PrWatcher {
    gh: Arc<dyn GhBackend>,
    inbox: Arc<WakeInbox>,
    dir: Option<VerifiedDir>,
    lock_path: Option<std::path::PathBuf>,
    toggles: Option<crate::toggles::ToggleStore>,
    watches: Mutex<Live>,
    running: AtomicBool,
    last_tick: Mutex<Option<Instant>>,
}

struct TickSlot(Arc<PrWatcher>);

impl Drop for TickSlot {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl PrWatcher {
    /// Create a watcher. With `state_dir`, watches persist in `pr_watches.json` there.
    pub fn new(
        gh: Arc<dyn GhBackend>,
        inbox: Arc<WakeInbox>,
        state_dir: Option<&Path>,
    ) -> io::Result<Self> {
        let (dir, watches) = match state_dir {
            Some(path) => {
                let dir = VerifiedDir::strict(&std::path::absolute(path)?)?;
                let watches = Self::read(&dir)?.unwrap_or_default();
                (Some(dir), watches)
            }
            None => (None, Live::default()),
        };
        Ok(Self {
            gh,
            inbox,
            dir,
            lock_path: state_dir.map(|p| p.join("pr_watches.lock")),
            toggles: state_dir.map(crate::toggles::ToggleStore::new),
            watches: Mutex::new(watches),
            running: AtomicBool::new(false),
            last_tick: Mutex::new(None),
        })
    }

    fn read(dir: &VerifiedDir) -> io::Result<Option<Live>> {
        Ok(match dir.bounded_read(STATE_FILE, MAX_STATE_BYTES) {
            Ok(data) => {
                let state: PersistedState = serde_json::from_slice(&data)
                    .map_err(|_| io::Error::other("invalid pr watch state"))?;
                if state.version != STATE_VERSION
                    || state.watches.len() > MAX_WATCHES
                    || !pr_links::valid(&state.links)
                {
                    return Err(io::Error::other("invalid pr watch state"));
                }
                Some(Live { watches: state.watches, links: state.links })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        })
    }

    // Hold the local mutex first, then the sidecar through atomic replacement.
    // Never retain either guard across a GitHub request.
    fn refresh(&self, live: &mut Live) -> Result<Option<fw_core::storage::SidecarLock>, PrWatchError> {
        let failure = |_| PrWatchError::new(503, "pr_watch_persistence_failed");
        if let (Some(dir), Some(path)) = (&self.dir, &self.lock_path) {
            let guard = crate::storage::store_lock(path).map_err(failure)?;
            // A peer removing the last watch persists an explicit empty list.
            // Keep the last good snapshot if a failed replacement left no file.
            if let Some(rows) = Self::read(dir).map_err(failure)? {
                *live = rows;
            }
            return Ok(Some(guard));
        }
        Ok(None)
    }

    fn snapshot(&self) -> Result<Live, PrWatchError> {
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        Ok(live.clone())
    }

    fn commit(&self, live: &mut Live, next: Live) -> Result<(), PrWatchError> {
        if let Some(dir) = &self.dir {
            let state = PersistedState {
                version: STATE_VERSION,
                watches: next.watches,
                links: next.links,
            };
            let failure = || PrWatchError::new(503, "pr_watch_persistence_failed");
            let bytes = serde_json::to_vec(&state).map_err(|_| failure())?;
            if bytes.len() > MAX_STATE_BYTES {
                return Err(failure());
            }
            dir.atomic_replace(STATE_FILE, &bytes).map_err(|_| failure())?;
            *live = Live { watches: state.watches, links: state.links };
        } else {
            *live = next;
        }
        Ok(())
    }

    /// Number of active watches.
    pub fn len(&self) -> usize {
        self.snapshot()
            .map_or_else(|_| lock(&self.watches).watches.len(), |live| live.watches.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `GET /v1/prs`: active watches plus thread links (which outlive watches).
    pub fn list(&self) -> Value {
        let Live { watches, links } =
            self.snapshot().unwrap_or_else(|_| lock(&self.watches).clone());
        let watching = |link: &PrLink| {
            watches.iter().any(|w| w.pr == link.pr && w.thread_id.as_deref() == Some(&link.thread_id))
        };
        json!({
            "watches": watches.iter().map(PrWatch::to_json).collect::<Vec<_>>(),
            "count": watches.len(),
            "max_watches": MAX_WATCHES,
            "links": links.iter().map(|l| l.to_json(watching(l))).collect::<Vec<_>>(),
            "link_count": links.len(),
            "max_links": pr_links::MAX_LINKS,
        })
    }

    /// `POST /v1/prs/links`: link a PR to a thread without watching it. Idempotent.
    pub fn link(&self, url: &str, thread_id: &str, now: DateTime<Utc>) -> Result<Value, PrWatchError> {
        let pr = parse_pr_url(url)?;
        crate::threads::validate_id(thread_id)
            .map_err(|_| PrWatchError::new(400, "invalid_thread_id"))?;
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let snapshot = next
            .watches
            .iter()
            .find(|w| w.pr == pr && w.thread_id.as_deref() == Some(thread_id))
            .and_then(|w| w.snapshot.clone());
        let created = pr_links::upsert(&mut next.links, &pr, thread_id, &now.to_rfc3339(), snapshot.as_ref(), None)?;
        let id = pr_links::link_id(&pr, thread_id);
        let watching = snapshot.is_some();
        let mut body = next.links.iter().find(|l| l.id == id).map(|l| l.to_json(watching)).unwrap_or_default();
        if created {
            self.commit(&mut live, next)?;
        }
        body["created"] = json!(created);
        Ok(body)
    }

    /// `DELETE /v1/prs/links/{id}`: remove a link. An active watch is left untouched.
    pub fn unlink(&self, id: &str) -> Result<Value, PrWatchError> {
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        let mut next = live.clone();
        let index = next.links.iter().position(|l| l.id == id).ok_or(PrWatchError::new(404, "not_found"))?;
        let removed = next.links.remove(index);
        self.commit(&mut live, next)?;
        let mut body = removed.to_json(false);
        body["linked"] = json!(false);
        Ok(body)
    }

    /// `POST /v1/prs/watch`: validate, observe once, and store the watch. Idempotent per
    /// (PR, thread). A PR that is already merged or closed is reported, not stored.
    pub fn watch(
        &self,
        url: &str,
        thread_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Value, PrWatchError> {
        let pr = parse_pr_url(url)?;
        if let Some(thread) = thread_id {
            crate::threads::validate_id(thread)
                .map_err(|_| PrWatchError::new(400, "invalid_thread_id"))?;
        }
        let id = watch_id(&pr, thread_id);
        {
            let watches = self.snapshot()?.watches;
            if let Some(existing) = watches.iter().find(|w| w.id == id) {
                let mut body = existing.to_json();
                body["watching"] = json!(true);
                body["created"] = json!(false);
                return Ok(body);
            }
            if watches.len() >= MAX_WATCHES {
                return Err(PrWatchError::new(409, "watch_limit_reached"));
            }
        }
        let snapshot = snapshot_from_view(&self.gh.pr_view(&pr)?)?;
        let mut watch = PrWatch {
            id: id.clone(),
            pr,
            thread_id: thread_id.map(str::to_owned),
            created_at: now.to_rfc3339(),
            last_polled_at: Some(now.to_rfc3339()),
            last_error: None,
            last_event: None,
            snapshot: Some(snapshot.clone()),
        };
        let stamp = now.to_rfc3339();
        if snapshot.state != PrLifecycle::Open {
            watch.last_event = diff(None, &snapshot).first().copied();
            if let Some(thread) = thread_id {
                let mut live = lock(&self.watches);
                let _guard = self.refresh(&mut live)?;
                let mut next = live.clone();
                pr_links::upsert(&mut next.links, &watch.pr, thread, &stamp, Some(&snapshot), watch.last_event)?;
                self.commit(&mut live, next)?;
            }
            let mut body = watch.to_json();
            body["watching"] = json!(false);
            body["created"] = json!(false);
            return Ok(body);
        }
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        let watches = &live.watches;
        if let Some(existing) = watches.iter().find(|w| w.id == id) {
            let mut body = existing.to_json();
            body["watching"] = json!(true);
            body["created"] = json!(false);
            return Ok(body);
        }
        if watches.len() >= MAX_WATCHES {
            return Err(PrWatchError::new(409, "watch_limit_reached"));
        }
        // Only a new PR consumes capacity. Multiple parent threads may follow the same PR.
        if let Some(store) = &self.toggles {
            let tracked: std::collections::HashSet<_> = watches.iter().map(|w| w.pr.url()).collect();
            if !tracked.contains(&watch.pr.url()) {
                let state = store.load().map_err(|_| PrWatchError::new(503, "engine_settings_unavailable"))?;
                crate::engine_limits_gate::admit_open_pr(&state, Some(tracked.len()))
                    .map_err(|_| PrWatchError::new(409, "open_pr_limit_reached"))?;
            }
        }
        let mut body = watch.to_json();
        let mut next = live.clone();
        // A full link table never blocks a watch; the response reports it.
        body["linked"] = json!(thread_id.is_some_and(|thread| {
            pr_links::upsert(&mut next.links, &watch.pr, thread, &stamp, Some(&snapshot), None).is_ok()
        }));
        next.watches.push(watch);
        self.commit(&mut live, next)?;
        body["watching"] = json!(true);
        body["created"] = json!(true);
        Ok(body)
    }

    /// `DELETE /v1/prs/watch/{id}`.
    pub fn unwatch(&self, id: &str) -> Result<Value, PrWatchError> {
        let mut live = lock(&self.watches);
        let _guard = self.refresh(&mut live)?;
        let index = live
            .watches
            .iter()
            .position(|w| w.id == id)
            .ok_or(PrWatchError::new(404, "not_found"))?;
        let mut next = live.clone();
        let removed = next.watches.remove(index);
        self.commit(&mut live, next)?;
        let mut body = removed.to_json();
        body["watching"] = json!(false);
        Ok(body)
    }

    fn watched_pr(&self, id: &str) -> Result<PrRef, PrWatchError> {
        self.snapshot()?
            .watches
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.pr.clone())
            .ok_or(PrWatchError::new(404, "not_found"))
    }

    fn current_failed_runs(&self, pr: &PrRef) -> Result<Vec<u64>, PrWatchError> {
        Ok(snapshot_from_view(&self.gh.pr_view(pr)?)?.failed_runs)
    }

    /// `GET /v1/prs/{id}/ci-logs`: failed-step logs of the PR's failing Actions runs, or the
    /// `gh pr checks` table when no failing run is identifiable. Logs are secret-redacted.
    pub fn ci_logs(
        &self,
        id: &str,
        run_id: Option<u64>,
        max_bytes: Option<usize>,
    ) -> Result<Value, PrWatchError> {
        let pr = self.watched_pr(id)?;
        let max_bytes = max_bytes
            .unwrap_or(DEFAULT_LOG_BYTES)
            .clamp(MIN_LOG_BYTES, MAX_LOG_BYTES);
        let request_deadline = Instant::now() + MAX_REQUEST_GH_BUDGET;
        let run_ids = match run_id {
            Some(0) => return Err(PrWatchError::new(400, "invalid_run_id")),
            Some(run) => vec![run],
            None => self.current_failed_runs(&pr)?,
        };
        if run_ids.is_empty() {
            if Instant::now() >= request_deadline {
                return Err(PrWatchError::new(504, "gh_timeout"));
            }
            let checks = self.gh.pr_checks(&pr, max_bytes)?;
            return Ok(json!({
                "id": id,
                "url": pr.url(),
                "source": "pr_checks",
                "runs": [],
                "checks": crate::worktrees::redact_multiline(&checks.text),
                "truncated": checks.truncated,
            }));
        }
        let take = run_ids.len().min(MAX_RUNS_PER_REQUEST);
        let per_run = (max_bytes / take).max(MIN_LOG_BYTES);
        let mut runs = Vec::new();
        for run in run_ids.iter().take(take) {
            if Instant::now() >= request_deadline {
                runs.push(json!({ "run_id": run, "error": "gh_timeout" }));
                break;
            }
            match self.gh.run_log_failed(&pr, *run, per_run) {
                Ok(out) => runs.push(json!({
                    "run_id": run,
                    "log": crate::worktrees::redact_multiline(&out.text),
                    "truncated": out.truncated,
                })),
                Err(GhError::Unavailable) => return Err(GhError::Unavailable.into()),
                Err(err) => runs.push(json!({ "run_id": run, "error": err.code() })),
            }
        }
        Ok(json!({
            "id": id,
            "url": pr.url(),
            "source": "run_log_failed",
            "runs": runs,
            "omitted_runs": run_ids.len() - take,
        }))
    }

    /// `POST /v1/prs/{id}/ci-rerun`: rerun failed jobs of one run, or of the PR's failing
    /// runs (409 `no_failed_runs` when none).
    pub fn ci_rerun(&self, id: &str, run_id: Option<u64>) -> Result<Value, PrWatchError> {
        let pr = self.watched_pr(id)?;
        let request_deadline = Instant::now() + MAX_REQUEST_GH_BUDGET;
        let run_ids = match run_id {
            Some(0) => return Err(PrWatchError::new(400, "invalid_run_id")),
            Some(run) => vec![run],
            None => self.current_failed_runs(&pr)?,
        };
        if run_ids.is_empty() {
            return Err(PrWatchError::new(409, "no_failed_runs"));
        }
        let mut rerun = Vec::new();
        let mut errors = Vec::new();
        for run in run_ids.iter().take(MAX_RUNS_PER_REQUEST) {
            if Instant::now() >= request_deadline {
                errors.push(json!({ "run_id": run, "error": "gh_timeout" }));
                break;
            }
            match self.gh.rerun_failed(&pr, *run) {
                Ok(()) => rerun.push(*run),
                Err(GhError::Unavailable) => return Err(GhError::Unavailable.into()),
                Err(err) => errors.push(json!({ "run_id": run, "error": err.code() })),
            }
        }
        if rerun.is_empty() {
            return Err(PrWatchError::new(502, "gh_failed"));
        }
        Ok(json!({
            "id": id,
            "url": pr.url(),
            "rerun": rerun,
            "errors": errors,
        }))
    }

    /// Poll up to [`MAX_POLLS_PER_TICK`] watches (least recently polled first), push one
    /// `pr_update` wake per transition, and drop merged or closed PRs. `gh` runs outside
    /// the watch lock so HTTP requests never wait on it.
    pub fn tick(&self, now: DateTime<Utc>) -> TickReport {
        let failed = || TickReport { errors: 1, ..TickReport::default() };
        let Ok(Live { watches: mut due, .. }) = self.snapshot() else {
            return failed();
        };
        due.sort_by(|a, b| a.last_polled_at.cmp(&b.last_polled_at));
        due.truncate(MAX_POLLS_PER_TICK);
        let mut results = Vec::with_capacity(due.len());
        for original in due {
            let result = self.gh.pr_view(&original.pr).and_then(|v| snapshot_from_view(&v));
            let gh_missing = matches!(result, Err(GhError::Unavailable));
            results.push((original, result));
            if gh_missing {
                break;
            }
        }
        let mut report = TickReport {
            polled: results.len(),
            ..TickReport::default()
        };
        let stamp = now.to_rfc3339();
        let mut live = lock(&self.watches);
        let Ok(_guard) = self.refresh(&mut live) else {
            report.errors += 1;
            return report;
        };
        let mut next = live.clone();
        let Live { watches, links } = &mut next;
        'watch: for (original, result) in results {
            let Some(index) = watches.iter().position(|w| w == &original) else {
                continue; // removed or changed by a peer while polling
            };
            let watch = &mut watches[index];
            watch.last_polled_at = Some(stamp.clone());
            let snapshot = match result {
                Ok(snapshot) => snapshot,
                Err(err) => {
                    watch.last_error = Some(err.code().into());
                    report.errors += 1;
                    continue;
                }
            };
            watch.last_error = None;
            let transitions = diff(watch.snapshot.as_ref(), &snapshot);
            if let Some(thread) = watch.thread_id.as_deref() {
                pr_links::observe(links, &watch.pr, thread, &stamp, &snapshot, transitions.last().copied());
            }
            let ends = transitions.iter().any(|t| t.ends_watch());
            for transition in &transitions {
                watch.last_event = Some(*transition);
                if let Some(thread) = watch.thread_id.as_deref() {
                    if self.inbox.push(
                        thread,
                        KIND_PR_UPDATE,
                        wake_payload(watch, &snapshot, *transition, ends),
                        stamp.clone(),
                    ) == 0 {
                        report.errors += 1;
                        continue 'watch;
                    }
                    report.wakes += 1;
                }
            }
            watch.snapshot = Some(snapshot);
            if ends {
                watches.remove(index);
                report.unwatched += 1;
            }
        }
        // Inbox delivery precedes removal. A failed commit may replay a wake,
        // but cannot silently retire a watch without delivering it.
        if self.commit(&mut live, next).is_err() {
            report.errors += 1;
            report.unwatched = 0;
        }
        report
    }

    /// Return true when a due worker starts; it holds `permit`. Only the worker reads watch state.
    pub fn spawn_tick_if_due(self: &Arc<Self>, interval: Duration, permit: impl Send + 'static) -> bool {
        {
            let mut last = lock(&self.last_tick);
            if last.is_some_and(|at| at.elapsed() < interval) {
                return false;
            }
            *last = Some(Instant::now());
            if self.running.swap(true, Ordering::AcqRel) {
                return false;
            }
        }
        let slot = (TickSlot(Arc::clone(self)), permit);
        thread::Builder::new()
            .name("fw-pr-watch-tick".into())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if !slot.0.0.is_empty() {
                        slot.0.0.tick(Utc::now());
                    }
                }));
                drop(slot);
            })
            .is_ok()
    }
}

fn wake_payload(
    watch: &PrWatch,
    snapshot: &PrSnapshot,
    transition: PrTransition,
    unwatched: bool,
) -> Value {
    json!({
        "watch_id": watch.id,
        "event": transition.as_str(),
        "url": watch.pr.url(),
        "repository": format!("{}/{}", watch.pr.owner, watch.pr.repo),
        "number": snapshot.number,
        "title": snapshot.title,
        "state": snapshot.state,
        "head_sha": snapshot.head_sha,
        "checks": snapshot.checks,
        "failed_checks": snapshot.failed_checks,
        "failed_runs": snapshot.failed_runs,
        "review_decision": snapshot.review_decision,
        "reviews": snapshot.reviews,
        "merge_state": snapshot.merge_state,
        "unwatched": unwatched,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use std::collections::{HashMap, VecDeque};

    /// Scripted `gh` backend: queued `pr_view` results per PR URL (the last one repeats).
    #[derive(Default)]
    pub(crate) struct FakeGh {
        pub views: Mutex<HashMap<String, VecDeque<Result<Value, GhError>>>>,
        pub logs: Mutex<HashMap<u64, Result<GhText, GhError>>>,
        pub checks: Mutex<Option<Result<GhText, GhError>>>,
        pub reruns: Mutex<Vec<u64>>,
        pub rerun_error: Mutex<Option<GhError>>,
        pub view_calls: Mutex<usize>,
    }

    impl FakeGh {
        pub(crate) fn push_view(&self, url: &str, view: Result<Value, GhError>) {
            lock(&self.views)
                .entry(url.to_owned())
                .or_default()
                .push_back(view);
        }
    }

    impl GhBackend for FakeGh {
        fn pr_view(&self, pr: &PrRef) -> Result<Value, GhError> {
            *lock(&self.view_calls) += 1;
            let mut views = lock(&self.views);
            let queue = views.get_mut(&pr.url()).ok_or(GhError::Unavailable)?;
            if queue.len() > 1 {
                queue.pop_front().unwrap()
            } else {
                queue.front().cloned().ok_or(GhError::Unavailable)?
            }
        }
        fn run_log_failed(
            &self,
            _pr: &PrRef,
            run_id: u64,
            _max_bytes: usize,
        ) -> Result<GhText, GhError> {
            lock(&self.logs)
                .get(&run_id)
                .cloned()
                .unwrap_or(Err(GhError::Failed("missing".into())))
        }
        fn pr_checks(&self, _pr: &PrRef, _max_bytes: usize) -> Result<GhText, GhError> {
            lock(&self.checks).clone().unwrap_or(Err(GhError::Unavailable))
        }
        fn rerun_failed(&self, _pr: &PrRef, run_id: u64) -> Result<(), GhError> {
            if let Some(err) = lock(&self.rerun_error).clone() {
                return Err(err);
            }
            lock(&self.reruns).push(run_id);
            Ok(())
        }
    }

    pub(crate) const URL: &str = "https://github.com/acme/widgets/pull/42";

    fn check_run(name: &str, status: &str, conclusion: &str, run: u64) -> Value {
        json!({
            "__typename": "CheckRun",
            "name": name,
            "status": status,
            "conclusion": conclusion,
            "detailsUrl": format!("https://github.com/acme/widgets/actions/runs/{run}/job/9"),
        })
    }

    pub(crate) fn view(state: &str, head: &str, checks: Vec<Value>, decision: &str) -> Value {
        json!({
            "number": 42,
            "title": "Add widgets",
            "state": state,
            "isDraft": false,
            "headRefOid": head,
            "reviewDecision": decision,
            "latestReviews": [],
            "mergeStateStatus": "CLEAN",
            "statusCheckRollup": checks,
        })
    }

    fn passing() -> Vec<Value> {
        vec![check_run("build", "COMPLETED", "SUCCESS", 100)]
    }

    fn pending() -> Vec<Value> {
        vec![check_run("build", "IN_PROGRESS", "", 100)]
    }

    fn failing() -> Vec<Value> {
        vec![
            check_run("build", "COMPLETED", "FAILURE", 100),
            check_run("lint", "COMPLETED", "SUCCESS", 101),
            check_run("test", "COMPLETED", "TIMED_OUT", 102),
        ]
    }

    fn watcher(gh: Arc<FakeGh>) -> (Arc<PrWatcher>, Arc<WakeInbox>) {
        let inbox = Arc::new(WakeInbox::new());
        let watcher = PrWatcher::new(gh, inbox.clone(), None).unwrap();
        (Arc::new(watcher), inbox)
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn parse_pr_url_accepts_canonical_and_view_suffixes() {
        let pr = parse_pr_url("https://github.com/acme/widgets/pull/42/files?x=1#top").unwrap();
        assert_eq!(pr.url(), URL);
        assert_eq!(pr.repo_arg(), "acme/widgets");
        let ghe = parse_pr_url("https://GHE.example.com/org/repo.rs/pull/7").unwrap();
        assert_eq!(ghe.repo_arg(), "ghe.example.com/org/repo.rs");
        for bad in [
            "http://github.com/acme/widgets/pull/42",
            "https://github.com/acme/widgets/issues/42",
            "https://github.com/acme/widgets/pull/0",
            "https://github.com/acme/widgets/pull/abc",
            "https://github.com/acme/../pull/1",
            "https://github.com/-acme/widgets/pull/1",
            "https://github.com/acme/widgets/pull/1/files/extra",
            "https://localhost/acme/widgets/pull/1",
            "https://github.com/acme/widgets/pull/1\n",
            "https://github.com/acme/widgets/pull/12345678901",
            "github.com/acme/widgets/pull/1",
        ] {
            assert_eq!(
                parse_pr_url(bad).unwrap_err().code,
                "invalid_pr_url",
                "{bad:?}"
            );
        }
    }

    #[test]
    fn snapshot_classifies_check_runs_and_status_contexts() {
        let mut checks = failing();
        checks.push(json!({"__typename":"StatusContext","context":"ci/legacy","state":"PENDING"}));
        checks.push(json!({"__typename":"CheckRun","name":"docs","status":"COMPLETED","conclusion":"SKIPPED"}));
        let snap = snapshot_from_view(&view("OPEN", "abc", checks, "REVIEW_REQUIRED")).unwrap();
        assert_eq!(snap.checks.total, 5);
        assert_eq!(snap.checks.failed, 2);
        assert_eq!(snap.checks.passed, 1);
        assert_eq!(snap.checks.pending, 1);
        assert_eq!(snap.checks.skipped, 1);
        assert_eq!(snap.checks.overall, ChecksOverall::Pending);
        assert_eq!(snap.failed_checks, vec!["build", "test"]);
        assert_eq!(snap.failed_runs, vec![100, 102]);

        let failed = snapshot_from_view(&view("OPEN", "abc", failing(), "")).unwrap();
        assert_eq!(failed.checks.overall, ChecksOverall::Failing);
        assert_eq!(failed.review_decision, None);
        let none = snapshot_from_view(&view("OPEN", "abc", vec![], "")).unwrap();
        assert_eq!(none.checks.overall, ChecksOverall::None);
        let status_fail = snapshot_from_view(&view(
            "OPEN",
            "abc",
            vec![json!({"context":"ci/x","state":"ERROR"})],
            "",
        ))
        .unwrap();
        assert_eq!(status_fail.checks.overall, ChecksOverall::Failing);
        assert!(snapshot_from_view(&json!({"number": 1, "state": "WEIRD"})).is_err());
        assert!(snapshot_from_view(&json!({"state": "OPEN"})).is_err());
    }

    #[test]
    fn run_id_parsing_is_strict() {
        assert_eq!(
            run_id_from_url("https://github.com/a/b/actions/runs/123/job/4"),
            Some(123)
        );
        assert_eq!(run_id_from_url("https://github.com/a/b/actions/runs/x"), None);
        assert_eq!(run_id_from_url("https://ci.example.com/build/5"), None);
        assert_eq!(run_id_from_url("https://github.com/a/b/actions/runs/0"), None);
    }

    #[test]
    fn diff_detects_terminal_checks_reviews_and_lifecycle() {
        let snap = |state: &str, head: &str, checks: Vec<Value>, decision: &str| {
            snapshot_from_view(&view(state, head, checks, decision)).unwrap()
        };
        let pending_a = snap("OPEN", "a", pending(), "");
        let passing_a = snap("OPEN", "a", passing(), "");
        let failing_a = snap("OPEN", "a", failing(), "");
        let passing_b = snap("OPEN", "b", passing(), "");
        let approved = snap("OPEN", "a", passing(), "APPROVED");
        let merged = snap("MERGED", "a", passing(), "APPROVED");
        let closed = snap("CLOSED", "a", passing(), "");

        assert!(diff(None, &pending_a).is_empty());
        assert_eq!(diff(None, &merged), vec![PrTransition::Merged]);
        assert!(diff(Some(&pending_a), &pending_a).is_empty());
        assert_eq!(
            diff(Some(&pending_a), &passing_a),
            vec![PrTransition::ChecksPassed]
        );
        assert_eq!(
            diff(Some(&passing_a), &failing_a),
            vec![PrTransition::ChecksFailed]
        );
        // Same terminal state on the same head: no repeat wake.
        assert!(diff(Some(&passing_a), &passing_a).is_empty());
        // New head reaching the same terminal state wakes again.
        assert_eq!(
            diff(Some(&passing_a), &passing_b),
            vec![PrTransition::ChecksPassed]
        );
        // Terminal -> pending is not wake-worthy.
        assert!(diff(Some(&passing_a), &pending_a).is_empty());
        assert_eq!(
            diff(Some(&passing_a), &approved),
            vec![PrTransition::ReviewChanged]
        );
        assert_eq!(diff(Some(&approved), &merged), vec![PrTransition::Merged]);
        assert_eq!(diff(Some(&passing_a), &closed), vec![PrTransition::Closed]);

        let mut reviewed = passing_a.clone();
        reviewed.reviews = vec!["octo:COMMENTED".into()];
        assert_eq!(
            diff(Some(&passing_a), &reviewed),
            vec![PrTransition::ReviewChanged]
        );
    }

    include!("pr_watch_limits_tests.rs");

    #[test]
    fn tick_emits_wakes_on_transitions_and_auto_unwatches_on_merge() {
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
        gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
        gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
        gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
        gh.push_view(URL, Ok(view("MERGED", "b", passing(), "APPROVED")));
        let (watcher, inbox) = watcher(gh);
        watcher.watch(URL, Some("thr_parent"), now()).unwrap();

        // Still pending: no wake.
        let report = watcher.tick(now());
        assert_eq!((report.polled, report.wakes), (1, 0));
        // Checks fail: one wake carrying the failing run ids.
        let report = watcher.tick(now());
        assert_eq!(report.wakes, 1);
        let events = inbox.events_for("thr_parent");
        assert_eq!(events[0].kind, KIND_PR_UPDATE);
        assert_eq!(events[0].payload["event"], "checks_failed");
        assert_eq!(events[0].payload["failed_runs"], json!([100, 102]));
        assert_eq!(events[0].payload["unwatched"], false);
        // Unchanged failing state: no duplicate wake.
        assert_eq!(watcher.tick(now()).wakes, 0);
        // Merge (with new head, passing checks and approval): three wakes, then unwatched.
        let report = watcher.tick(now());
        assert_eq!(report.unwatched, 1);
        let kinds: Vec<String> = inbox
            .events_for("thr_parent")
            .iter()
            .skip(1)
            .map(|e| e.payload["event"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(kinds, vec!["checks_passed", "review_changed", "merged"]);
        assert!(
            inbox
                .events_for("thr_parent")
                .last()
                .unwrap()
                .payload["unwatched"]
                .as_bool()
                .unwrap()
        );
        assert!(watcher.is_empty());
        assert_eq!(watcher.tick(now()), TickReport::default());
    }

    #[test]
    fn tick_records_gh_errors_without_dropping_watches() {
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
        let (watcher, inbox) = watcher(gh.clone());
        watcher.watch(URL, Some("thr_parent"), now()).unwrap();
        lock(&gh.views).insert(URL.into(), VecDeque::from([Err(GhError::Unavailable)]));
        let report = watcher.tick(now());
        assert_eq!((report.polled, report.errors, report.wakes), (1, 1, 0));
        assert_eq!(watcher.list()["watches"][0]["last_error"], "gh_unavailable");
        assert_eq!(watcher.len(), 1);
        assert_eq!(inbox.latest_sequence(), 0);
        lock(&gh.views).insert(
            URL.into(),
            VecDeque::from([Ok(view("OPEN", "a", passing(), ""))]),
        );
        assert_eq!(watcher.tick(now()).wakes, 1);
        assert_eq!(watcher.list()["watches"][0]["last_error"], Value::Null);
    }

    #[test]
    fn spawn_tick_if_due_is_bounded_and_skips_empty_watchers() {
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
        let (watcher, _) = watcher(gh);
        // Keep the worker in the empty probe while testing single-flight.
        let guard = lock(&watcher.watches);
        let other = Arc::clone(&watcher);
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || tx.send(other.spawn_tick_if_due(Duration::ZERO, ())).unwrap());
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(!watcher.spawn_tick_if_due(Duration::ZERO, ()));
        drop(guard);
        let start = Instant::now();
        while watcher.running.load(Ordering::Acquire) {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(5));
        }
        watcher.watch(URL, None, now()).unwrap();
        // The empty probe started the interval, so the next loop pass does not re-probe.
        assert!(!watcher.spawn_tick_if_due(Duration::from_secs(3600), ()), "empty probe throttled");
        assert!(watcher.spawn_tick_if_due(Duration::ZERO, ()));
        assert!(
            !watcher.spawn_tick_if_due(Duration::from_secs(3600), ()),
            "interval not elapsed"
        );
    }

    #[test]
    fn skipped_only_or_missing_checks_are_never_green() {
        let skipped = json!({"name":"s","status":"COMPLETED","conclusion":"SKIPPED"});
        let only_skipped = snapshot_from_view(&view("OPEN", "a", vec![skipped.clone()], "")).unwrap();
        assert_eq!(only_skipped.checks.overall, ChecksOverall::None);
        let mut missing = view("OPEN", "a", vec![], "");
        missing.as_object_mut().unwrap().remove("statusCheckRollup");
        let missing = snapshot_from_view(&missing).unwrap();
        assert_eq!(missing.checks.overall, ChecksOverall::None);
        let mut with_pass = passing();
        with_pass.push(skipped);
        let green = snapshot_from_view(&view("OPEN", "a", with_pass, "")).unwrap();
        assert_eq!(green.checks.overall, ChecksOverall::Passing);
        // A watch with no baseline never emits checks_passed.
        assert!(diff(Some(&missing), &only_skipped).is_empty());
    }

    #[test]
    fn thread_links_outlive_unwatch_and_merge() {
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
        gh.push_view(URL, Ok(view("MERGED", "a", passing(), "")));
        let (watcher, _) = watcher(gh);
        let body = watcher.watch(URL, Some("thr_parent"), now()).unwrap();
        assert_eq!(body["linked"], true);
        assert_eq!(watcher.list()["links"][0]["watching"], true);
        watcher.tick(now());
        let list = watcher.list();
        assert_eq!(list["count"], 0);
        assert_eq!(list["links"][0]["state"], "merged");
        assert_eq!(list["links"][0]["last_event"], "merged");
        assert_eq!(list["links"][0]["watching"], false);
        let id = list["links"][0]["id"].as_str().unwrap().to_owned();
        let again = watcher.link(URL, "thr_parent", now()).unwrap();
        assert_eq!(again["id"], json!(id));
        assert_eq!(again["created"], false);
        assert_eq!(watcher.link(URL, "thr_other", now()).unwrap()["created"], true);
        assert_eq!(watcher.link(URL, "../x", now()).unwrap_err().code, "invalid_thread_id");
        watcher.unlink(&id).unwrap();
        assert_eq!(watcher.unlink(&id).unwrap_err().code, "not_found");
        assert_eq!(watcher.list()["link_count"], 1);
    }

    #[test]
    fn ci_logs_fetch_failed_runs_and_redact_secrets() {
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
        lock(&gh.logs).insert(
            100,
            Ok(GhText {
                text: "step failed\n-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----\ndone".into(),
                truncated: true,
            }),
        );
        let (watcher, _) = watcher(gh.clone());
        let id = watcher.watch(URL, None, now()).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let logs = watcher.ci_logs(&id, None, None).unwrap();
        assert_eq!(logs["source"], "run_log_failed");
        let runs = logs["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2);
        let log = runs[0]["log"].as_str().unwrap();
        assert!(log.contains("step failed"));
        assert!(!log.contains("MIIabc"), "private key must be redacted: {log}");
        assert_eq!(runs[0]["truncated"], true);
        assert_eq!(runs[1]["error"], "gh_failed");
        assert_eq!(watcher.ci_logs("pr_nope", None, None).unwrap_err().status, 404);
        assert_eq!(
            watcher.ci_logs(&id, Some(0), None).unwrap_err().code,
            "invalid_run_id"
        );
    }

    #[test]
    fn ci_logs_fall_back_to_pr_checks_without_failed_runs() {
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
        *lock(&gh.checks) = Some(Ok(GhText {
            text: "build\tpending\t0\thttps://x\n".into(),
            truncated: false,
        }));
        let (watcher, _) = watcher(gh);
        let id = watcher.watch(URL, None, now()).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let logs = watcher.ci_logs(&id, None, Some(10)).unwrap();
        assert_eq!(logs["source"], "pr_checks");
        assert!(logs["checks"].as_str().unwrap().contains("pending"));
    }

    #[test]
    fn ci_rerun_targets_failed_runs_and_rejects_green_prs() {
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", failing(), "")));
        let (watcher, _) = watcher(gh.clone());
        let id = watcher.watch(URL, None, now()).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let body = watcher.ci_rerun(&id, None).unwrap();
        assert_eq!(body["rerun"], json!([100, 102]));
        assert_eq!(*lock(&gh.reruns), vec![100, 102]);
        assert_eq!(watcher.ci_rerun(&id, Some(7)).unwrap()["rerun"], json!([7]));

        lock(&gh.views).insert(URL.into(), VecDeque::from([Ok(view("OPEN", "a", passing(), ""))]));
        let err = watcher.ci_rerun(&id, None).unwrap_err();
        assert_eq!((err.status, err.code), (409, "no_failed_runs"));

        *lock(&gh.rerun_error) = Some(GhError::Unavailable);
        assert_eq!(watcher.ci_rerun(&id, Some(7)).unwrap_err().code, "gh_unavailable");
        *lock(&gh.rerun_error) = Some(GhError::Failed("x".into()));
        assert_eq!(watcher.ci_rerun(&id, Some(7)).unwrap_err().code, "gh_failed");
    }

    #[test]
    fn read_tail_keeps_only_the_last_bytes() {
        let data = vec![b'a'; 100_000]
            .into_iter()
            .chain(b"END".iter().copied())
            .collect::<Vec<u8>>();
        let out = read_tail(&data[..], 1024).unwrap();
        assert!(out.truncated);
        assert_eq!(out.text.len(), 1024);
        assert!(out.text.ends_with("END"));
        let small = read_tail(&b"hello"[..], 1024).unwrap();
        assert_eq!(small, GhText { text: "hello".into(), truncated: false });
    }
}
