//! PR references, error types, snapshots, and state transitions for [`super::PrWatcher`].
#![forbid(unsafe_code)]

use super::gh::GhError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_FAILED_CHECK_NAMES: usize = 20;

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
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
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
        created_at: text("createdAt"),
        merged_at: text("mergedAt"),
        closed_at: text("closedAt"),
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
