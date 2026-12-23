//! GitHub repository release auto-updater with 1-button complete removal.
//!
//! Pure-std + existing workspace crates (`chrono`, `fw-core`, `semver`, `serde`,
//! `serde_json`), `#![forbid(unsafe_code)]`, zero new dependencies.
//!
//! Routes wired in [`crate::http`]:
//! - `GET /v1/updater/status`
//! - `POST /v1/updater/check`
//! - `POST /v1/updater/remove`
//! - `POST /v1/updater/restore`
//!
//! Removal writes `<state_dir>/updater-removed.json` atomically via
//! [`crate::storage::atomic`], clears persisted update schedule entries, and
//! fails closed with zero outbound network calls (including across restarts and
//! on corrupt/redirected tombstones) until the user explicitly opts back in via
//! `POST /v1/updater/restore`.
#![forbid(unsafe_code)]

use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response},
    schedules::{SCHEDULES_FILE_NAME, ScheduleAccess, ScheduleRecord, ScheduleStore},
    storage::{
        atomic, ensure_dir_no_reparse, read as storage_read, regular_exists_no_follow,
        remove_if_present, verify_dir_no_reparse,
    },
};
use chrono::{DateTime, SecondsFormat, Utc};
use fw_core::json::{Limits, parse_strict};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fmt,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Route path for reading auto-updater status.
pub const UPDATER_STATUS_PATH: &str = "/v1/updater/status";
/// Route path for checking the latest GitHub release.
pub const UPDATER_CHECK_PATH: &str = "/v1/updater/check";
/// Route path for 1-button complete auto-updater removal.
pub const UPDATER_REMOVE_PATH: &str = "/v1/updater/remove";
/// Route path for explicit opt-in auto-updater restore.
pub const UPDATER_RESTORE_PATH: &str = "/v1/updater/restore";

/// Default GitHub repository (`owner/name`) checked for releases.
pub const DEFAULT_UPDATER_REPO: &str = "AriJaeKim/orbis";
/// Required URL prefix for GitHub Releases API requests.
pub const GITHUB_API_REPOS_PREFIX: &str = "https://api.github.com/repos/";
/// Required URL suffix for GitHub Releases API latest-release requests.
pub const GITHUB_RELEASES_LATEST_SUFFIX: &str = "/releases/latest";
/// Canonical GitHub Releases API URL for [`DEFAULT_UPDATER_REPO`].
pub const GITHUB_RELEASES_LATEST_URL: &str =
    "https://api.github.com/repos/AriJaeKim/orbis/releases/latest";
/// Allowed URL prefix for release HTML pages returned by GitHub.
pub const GITHUB_HTML_URL_PREFIX: &str = "https://github.com/";

/// Tombstone file written inside `<state_dir>` when the user removes the updater.
pub const UPDATER_TOMBSTONE_FILE_NAME: &str = "updater-removed.json";
/// Persisted check metadata file inside `<state_dir>`.
pub const UPDATER_STATE_FILE_NAME: &str = "updater-state.json";
/// Pending binary swap journal written by [`crate::updater`] inside the install dir.
const UPDATER_PENDING_JOURNAL_FILE_NAME: &str = ".fw-update-pending.json";
const UPDATER_PENDING_JOURNAL_LIMIT_BYTES: usize = 512;
/// Exact reserved schedule IDs owned by the auto-updater.
pub const UPDATER_SCHEDULE_IDS: &[&str] = &["fw-updater", "fw-repo-updater"];

/// Upper bound on `POST /v1/updater/{check,remove,restore}` request bodies (1 KiB).
pub const MAX_UPDATER_BODY_BYTES: usize = 1024;
/// Upper bound on persisted `<state_dir>/updater-removed.json` file size (4 KiB).
pub const MAX_TOMBSTONE_FILE_BYTES: usize = 4 * 1024;
/// Upper bound on persisted `<state_dir>/updater-state.json` file size (16 KiB).
pub const MAX_UPDATER_STATE_FILE_BYTES: usize = 16 * 1024;
/// Upper bound on GitHub Releases API response bodies (512 KiB).
pub const MAX_GITHUB_RESPONSE_BYTES: usize = 512 * 1024;
/// Extra trailing bytes reserved for curl's `\n%{http_code}` trailer.
const CURL_STATUS_TRAILER_ALLOWANCE_BYTES: usize = 16;
/// Upper bound on stderr captured from curl (4 KiB).
const CURL_STDERR_LIMIT_BYTES: usize = 4 * 1024;
/// Maximum accepted length of a GitHub release `tag_name`.
pub const MAX_TAG_NAME_LEN: usize = 128;
/// Maximum accepted length of a validated HTTPS URL.
pub const MAX_URL_LEN: usize = 2048;
/// Maximum accepted length of a rollback SHA string.
pub const MAX_ROLLBACK_SHA_LEN: usize = 64;
/// Default outbound HTTP timeout for GitHub release checks, in seconds.
pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 15;
/// Extra grace window before killing a hung curl child process, in seconds.
const PROCESS_KILL_GRACE_SECS: u64 = 2;
/// Poll interval while waiting on the curl subprocess, in milliseconds.
const SUBPROCESS_POLL_INTERVAL_MS: u64 = 25;
/// Maximum HTTPS redirects allowed by curl.
const CURL_MAX_REDIRS: &str = "3";
const GITHUB_ACCEPT_HEADER: &str = "Accept: application/vnd.github+json";
const GITHUB_API_VERSION_HEADER: &str = "X-GitHub-Api-Version: 2022-11-28";
const UPDATER_STATE_SCHEMA_VERSION: u8 = 1;
const MIN_HTTP_STATUS: u16 = 100;
const MAX_HTTP_STATUS: u16 = 599;
const HTTP_STATUS_OK: u16 = 200;
const HTTP_STATUS_BAD_REQUEST: u16 = 400;
const HTTP_STATUS_NOT_FOUND: u16 = 404;
const HTTP_STATUS_METHOD_NOT_ALLOWED: u16 = 405;
const HTTP_STATUS_GONE: u16 = 410;
const HTTP_STATUS_TOO_MANY_REQUESTS: u16 = 429;
const HTTP_STATUS_BAD_GATEWAY: u16 = 502;
const HTTP_STATUS_SERVICE_UNAVAILABLE: u16 = 503;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Schema-validated tombstone persisted at `<state_dir>/updater-removed.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdaterTombstone {
    pub removed: bool,
    pub removed_at: String,
}

/// Persisted release-check metadata stored at `<state_dir>/updater-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedUpdaterState {
    schema_version: u8,
    #[serde(default)]
    latest_version: Option<String>,
    #[serde(default)]
    last_checked_at: Option<String>,
    #[serde(default)]
    rollback_sha: Option<String>,
    #[serde(default)]
    release_url: Option<String>,
}

impl Default for PersistedUpdaterState {
    fn default() -> Self {
        Self {
            schema_version: UPDATER_STATE_SCHEMA_VERSION,
            latest_version: None,
            last_checked_at: None,
            rollback_sha: None,
            release_url: None,
        }
    }
}

/// Public status payload returned by `GET /v1/updater/status` and `POST /v1/updater/check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdaterStatus {
    pub schema_version: u8,
    pub enabled: bool,
    pub removed: bool,
    pub repo: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub last_checked_at: Option<String>,
    pub rollback_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_binary_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_available: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
}

/// Response payload returned by `POST /v1/updater/remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdaterRemoveResult {
    pub schema_version: u8,
    pub ok: bool,
    pub enabled: bool,
    pub removed: bool,
    pub removed_at: String,
    pub cleared_schedules: usize,
    pub deleted_schedule_ids: Vec<String>,
    pub repo: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub last_checked_at: Option<String>,
    pub rollback_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_binary_sha256: Option<String>,
}

/// Response payload returned by `POST /v1/updater/restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdaterRestoreResult {
    pub schema_version: u8,
    pub ok: bool,
    pub enabled: bool,
    pub removed: bool,
    pub repo: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub last_checked_at: Option<String>,
    pub rollback_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_binary_sha256: Option<String>,
}

/// Parsed fields extracted from GitHub's `/releases/latest` JSON payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGitHubRelease {
    pub tag_name: String,
    pub version: String,
    pub html_url: Option<String>,
}

/// Bounded HTTP response returned by [`GitHubReleaseTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Injectable HTTPS transport for checking GitHub Releases (`releases/latest`).
///
/// Unit tests inject a mock or call-counting transport to prove fail-closed
/// zero-network behavior after `POST /v1/updater/remove`.
pub trait GitHubReleaseTransport: Send + Sync {
    fn get_latest_release(&self, url: &str) -> Result<TransportResponse, String>;
}

/// Errors produced by [`RepoUpdater`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoUpdaterError {
    /// Auto-updater was removed by the user (`410 Gone`, `updater_removed`).
    Removed,
    Managed,
    /// State directory, tombstone, or state file is corrupt, redirected, or unreadable.
    StoreUnavailable(String),
    /// Invalid configuration or caller input (e.g. malformed rollback SHA).
    InvalidInput(String),
    /// Repository has no published release (`404` from GitHub).
    ReleaseNotFound,
    /// GitHub API returned `429 Too Many Requests`.
    RateLimited,
    /// Upstream transport failure or non-200 HTTP status.
    UpstreamUnavailable(String),
    /// GitHub response JSON was malformed, draft-only, or missing `tag_name`.
    InvalidReleasePayload(String),
    /// Schedule store cleanup failed during removal.
    ScheduleCleanupFailed(String),
}

impl fmt::Display for RepoUpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Managed => write!(f, "updates restricted by managed policy"),
            Self::Removed => write!(f, "auto-updater has been removed"),
            Self::StoreUnavailable(msg) => write!(f, "updater store unavailable: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid updater input: {msg}"),
            Self::ReleaseNotFound => write!(f, "no published GitHub release found"),
            Self::RateLimited => write!(f, "GitHub API rate limit exceeded"),
            Self::UpstreamUnavailable(msg) => write!(f, "GitHub release check failed: {msg}"),
            Self::InvalidReleasePayload(msg) => write!(f, "invalid GitHub release payload: {msg}"),
            Self::ScheduleCleanupFailed(msg) => {
                write!(f, "failed to clear persisted update schedule: {msg}")
            }
        }
    }
}

impl std::error::Error for RepoUpdaterError {}

/// Validate that a GitHub latest-release URL targets only `https://api.github.com/repos/<owner>/<repo>/releases/latest`.
#[must_use]
pub fn validate_github_release_url(url: &str) -> bool {
    if url.len() > MAX_URL_LEN
        || !url.starts_with(GITHUB_API_REPOS_PREFIX)
        || !url.ends_with(GITHUB_RELEASES_LATEST_SUFFIX)
        || !url
            .bytes()
            .all(|b| b.is_ascii() && !b.is_ascii_control() && !b.is_ascii_whitespace())
    {
        return false;
    }
    let repo_slice = &url[GITHUB_API_REPOS_PREFIX.len()..url.len() - GITHUB_RELEASES_LATEST_SUFFIX.len()];
    validate_repo_slug(repo_slice)
}

/// Validate a GitHub repository slug (`owner/repo`) with safe ASCII path characters.
#[must_use]
pub fn validate_repo_slug(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    if name.contains('/') {
        return false;
    }
    let valid_part = |part: &str| {
        !part.is_empty()
            && part.len() <= MAX_TAG_NAME_LEN
            && part != "."
            && part != ".."
            && !part.contains("..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    valid_part(owner) && valid_part(name)
}

/// Validate an optional rollback SHA string (1..=64 ASCII hex chars).
#[must_use]
pub fn validate_rollback_sha(sha: &str) -> bool {
    (1..=MAX_ROLLBACK_SHA_LEN).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_release_html_url(url: &str) -> bool {
    url.len() <= MAX_URL_LEN
        && url.starts_with(GITHUB_HTML_URL_PREFIX)
        && url
            .bytes()
            .all(|b| b.is_ascii() && !b.is_ascii_control() && !b.is_ascii_whitespace())
}

fn normalize_version_tag(tag_name: &str) -> String {
    let stripped = tag_name
        .strip_prefix('v')
        .or_else(|| tag_name.strip_prefix('V'))
        .unwrap_or(tag_name);
    if Version::parse(stripped).is_ok() {
        stripped.to_owned()
    } else {
        tag_name.to_owned()
    }
}

/// Compare `current_version` and `latest_version` using semver precedence.
/// Returns `None` when either version is not valid semver.
#[must_use]
pub fn compute_update_available(current_version: &str, latest_version: &str) -> Option<bool> {
    let cur = Version::parse(
        current_version
            .strip_prefix('v')
            .or_else(|| current_version.strip_prefix('V'))
            .unwrap_or(current_version),
    )
    .ok()?;
    let latest = Version::parse(
        latest_version
            .strip_prefix('v')
            .or_else(|| latest_version.strip_prefix('V'))
            .unwrap_or(latest_version),
    )
    .ok()?;
    Some(latest.cmp_precedence(&cur).is_gt())
}

/// Parse and validate a GitHub `/releases/latest` JSON body.
pub fn parse_github_release(body: &[u8]) -> Result<ParsedGitHubRelease, RepoUpdaterError> {
    let limits = Limits {
        max_bytes: MAX_GITHUB_RESPONSE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(body, limits)
        .map_err(|_| RepoUpdaterError::InvalidReleasePayload("invalid JSON".into()))?;
    let Some(obj) = value.as_object() else {
        return Err(RepoUpdaterError::InvalidReleasePayload(
            "expected JSON object".into(),
        ));
    };
    if obj.get("draft").and_then(Value::as_bool) == Some(true) {
        return Err(RepoUpdaterError::InvalidReleasePayload(
            "draft releases are not eligible".into(),
        ));
    }
    let tag_name = obj
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tag| {
            !tag.is_empty()
                && tag.len() <= MAX_TAG_NAME_LEN
                && tag
                    .bytes()
                    .all(|b| b.is_ascii() && !b.is_ascii_control() && !b.is_ascii_whitespace())
        })
        .ok_or_else(|| {
            RepoUpdaterError::InvalidReleasePayload("missing or invalid tag_name".into())
        })?
        .to_owned();
    let version = normalize_version_tag(&tag_name);
    let html_url = obj
        .get("html_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| validate_release_html_url(u))
        .map(ToOwned::to_owned);
    Ok(ParsedGitHubRelease {
        tag_name,
        version,
        html_url,
    })
}

/// Return `true` when a [`ScheduleRecord`] is explicitly owned by the auto-updater.
#[must_use]
pub fn is_updater_schedule(record: &ScheduleRecord) -> bool {
    let id = record.id.trim().to_ascii_lowercase();
    UPDATER_SCHEDULE_IDS.contains(&id.as_str())
}

const REFUSED_RELEASE_URL: &str = "refusing non-GitHub-API release URL";

/// Default HTTPS transport invoking `curl` directly (zero shells, `CREATE_NO_WINDOW`
/// on Windows, strict `https://` protocol enforcement, bounded output and timeout).
#[derive(Debug, Clone)]
pub struct CurlGitHubTransport {
    timeout_secs: u64,
}

impl Default for CurlGitHubTransport {
    fn default() -> Self {
        Self {
            timeout_secs: DEFAULT_HTTP_TIMEOUT_SECS,
        }
    }
}

impl CurlGitHubTransport {
    /// Create a transport with an explicit timeout in seconds (clamped to `>= 1`).
    #[must_use]
    pub fn with_timeout_secs(timeout_secs: u64) -> Self {
        Self {
            timeout_secs: timeout_secs.max(1),
        }
    }
}

fn drain_bounded_bytes<R: Read + Send + 'static>(
    mut pipe: R,
    limit: usize,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut pipe).take((limit + 1) as u64).read_to_end(&mut buf);
        buf
    })
}

fn split_curl_status_trailer(raw: &[u8]) -> Result<TransportResponse, String> {
    let trimmed = if raw.ends_with(b"\r\n") {
        &raw[..raw.len() - 2]
    } else if raw.ends_with(b"\n") {
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    let Some(split_at) = trimmed.iter().rposition(|&b| b == b'\n') else {
        return Err("missing HTTP status trailer from curl".into());
    };
    let body = &trimmed[..split_at];
    if body.len() > MAX_GITHUB_RESPONSE_BYTES {
        return Err("GitHub release response exceeds size limit".into());
    }
    let code_str = std::str::from_utf8(&trimmed[split_at + 1..])
        .map_err(|_| "non-UTF-8 HTTP status trailer from curl".to_owned())?
        .trim();
    let status: u16 = code_str
        .parse()
        .map_err(|_| format!("invalid HTTP status trailer: {code_str}"))?;
    if !(MIN_HTTP_STATUS..=MAX_HTTP_STATUS).contains(&status) {
        return Err(format!("out-of-range HTTP status: {status}"));
    }
    Ok(TransportResponse {
        status,
        body: body.to_vec(),
    })
}

impl CurlGitHubTransport {
    /// The exact `curl` invocation for `url`: HTTPS-only for the request and
    /// every redirect. Callers validate `url` first.
    fn command(&self, url: &str) -> Command {
        let user_agent = format!("fleet-watch-updater/{}", env!("CARGO_PKG_VERSION"));
        let timeout_arg = self.timeout_secs.to_string();
        let mut cmd = fw_core::child_env::command(fw_core::windows_host::curl_program(), fw_core::child_env::Child::Tool);
        cmd.arg("-q").args([
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--location",
            "--max-redirs",
            CURL_MAX_REDIRS,
            "--max-time",
            &timeout_arg,
            "-H",
            GITHUB_ACCEPT_HEADER,
            "-H",
            GITHUB_API_VERSION_HEADER,
            "-H",
            &format!("User-Agent: {user_agent}"),
            "--write-out",
            "\n%{http_code}",
            "--",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }
}

impl GitHubReleaseTransport for CurlGitHubTransport {
    fn get_latest_release(&self, url: &str) -> Result<TransportResponse, String> {
        if !validate_github_release_url(url) {
            return Err(REFUSED_RELEASE_URL.into());
        }
        let mut child = self
            .command(url)
            .spawn()
            .map_err(|e| format!("failed to spawn curl: {e}"))?;
        let stdout_handle = child.stdout.take().map(|pipe| {
            drain_bounded_bytes(
                pipe,
                MAX_GITHUB_RESPONSE_BYTES + CURL_STATUS_TRAILER_ALLOWANCE_BYTES,
            )
        });
        let stderr_handle = child
            .stderr
            .take()
            .map(|pipe| drain_bounded_bytes(pipe, CURL_STDERR_LIMIT_BYTES));

        let deadline =
            Instant::now() + Duration::from_secs(self.timeout_secs + PROCESS_KILL_GRACE_SECS);
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Some(h) = stdout_handle {
                            let _ = h.join();
                        }
                        if let Some(h) = stderr_handle {
                            let _ = h.join();
                        }
                        return Err("GitHub release check timed out".into());
                    }
                    thread::sleep(Duration::from_millis(SUBPROCESS_POLL_INTERVAL_MS));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return Err(format!("curl wait failed: {e}"));
                }
            }
        };

        let stdout = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        if !status.success() {
            let msg = String::from_utf8_lossy(&stderr).trim().to_owned();
            return Err(if msg.is_empty() {
                format!("curl exited with status {status}")
            } else {
                format!("curl failed: {msg}")
            });
        }
        if stdout.len() > MAX_GITHUB_RESPONSE_BYTES + CURL_STATUS_TRAILER_ALLOWANCE_BYTES {
            return Err("GitHub release response exceeds size limit".into());
        }
        split_curl_status_trailer(&stdout)
    }
}

/// Fail-closed GitHub repo auto-updater controller backed by `<state_dir>`.
pub struct RepoUpdater {
    state_dir: PathBuf,
    install_dir: Option<PathBuf>,
    repo: String,
    current_version: String,
    transport: Arc<dyn GitHubReleaseTransport>,
    lock: Mutex<()>,
    background_disabled: AtomicBool,
    policy_path: PathBuf,
}

impl fmt::Debug for RepoUpdater {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepoUpdater")
            .field("state_dir", &self.state_dir)
            .field("repo", &self.repo)
            .field("current_version", &self.current_version)
            .field(
                "background_disabled",
                &self.background_disabled.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}

impl RepoUpdater {
    /// Create a [`RepoUpdater`] rooted at `state_dir` using [`CurlGitHubTransport`].
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self::with_transport(state_dir, Arc::new(CurlGitHubTransport::default()))
    }

    /// Create a [`RepoUpdater`] with an injectable [`GitHubReleaseTransport`].
    #[must_use]
    pub fn with_transport(
        state_dir: impl Into<PathBuf>,
        transport: Arc<dyn GitHubReleaseTransport>,
    ) -> Self {
        let state_dir = state_dir.into();
        let initially_disabled = match read_tombstone_at(&state_dir) {
            Ok(Some(t)) => t.removed,
            Ok(None) => false,
            // Fail closed on corrupt/redirected tombstone or state dir.
            Err(_) => true,
        };
        Self {
            state_dir,
            install_dir: None,
            repo: DEFAULT_UPDATER_REPO.to_owned(),
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            transport,
            lock: Mutex::new(()),
            background_disabled: AtomicBool::new(initially_disabled),
            policy_path: fw_core::managed_policy::managed_policy_path(fw_core::managed_policy::PolicyPlatform::current()),
        }
    }

    /// Configure an explicit install directory for reading `.fw-update-pending.json`
    /// binary rollback hashes (`rollback_binary_sha256`).
    #[must_use]
    pub fn with_install_dir(mut self, install_dir: impl Into<PathBuf>) -> Self {
        self.install_dir = Some(install_dir.into());
        self
    }

    /// Override repository slug and current version (useful in tests or custom builds).
    #[must_use]
    pub fn with_repo_and_version(
        mut self,
        repo: impl Into<String>,
        current_version: impl Into<String>,
    ) -> Self {
        self.repo = repo.into();
        self.current_version = current_version.into();
        self
    }

    /// Path to `<state_dir>/updater-removed.json`.
    #[must_use]
    pub fn tombstone_path(&self) -> PathBuf {
        self.state_dir.join(UPDATER_TOMBSTONE_FILE_NAME)
    }

    /// Path to `<state_dir>/updater-state.json`.
    #[must_use]
    pub fn state_path(&self) -> PathBuf {
        self.state_dir.join(UPDATER_STATE_FILE_NAME)
    }

    /// Canonical GitHub API URL used by `POST /v1/updater/check`.
    #[must_use]
    pub fn releases_latest_url(&self) -> String {
        format!(
            "{GITHUB_API_REPOS_PREFIX}{}{GITHUB_RELEASES_LATEST_SUFFIX}",
            self.repo
        )
    }

    /// Fail-closed check: returns `true` when the updater has been removed or when
    /// the tombstone cannot be proven absent (corrupt/redirected).
    #[must_use]
    pub fn is_removed(&self) -> bool {
        if self.background_disabled.load(Ordering::Acquire) {
            return true;
        }
        match read_tombstone_at(&self.state_dir) {
            Ok(Some(t)) if t.removed => {
                self.background_disabled.store(true, Ordering::Release);
                true
            }
            Ok(Some(_)) | Ok(None) => false,
            Err(_) => {
                self.background_disabled.store(true, Ordering::Release);
                true
            }
        }
    }

    /// Return `true` only when background update checks are explicitly allowed.
    #[must_use]
    pub fn background_checks_enabled(&self) -> bool {
        !self.is_removed() && self.ensure_managed_updates().is_ok()
    }

    fn ensure_managed_updates(&self) -> Result<(), RepoUpdaterError> {
        let policy = fw_core::managed_policy::read_managed_policy_file(&self.policy_path)
            .map_err(|_| RepoUpdaterError::StoreUnavailable(crate::managed::UNAVAILABLE.into()))?;
        // This transport supports only the configured GitHub latest-release feed.
        if let Some(policy) = policy
            && (policy.updates_denial().is_some() || policy.limits.updates.as_ref()
                .and_then(|u| u.feed_url.as_ref()).is_some_and(|url| *url != self.releases_latest_url()))
        {
            return Err(RepoUpdaterError::Managed);
        }
        Ok(())
    }

    /// Read current status without making any network calls.
    pub fn status(&self) -> Result<UpdaterStatus, RepoUpdaterError> {
        let _guard = self.lock_guard();
        let tombstone = read_tombstone_at(&self.state_dir)?;
        let removed = tombstone.as_ref().is_some_and(|t| t.removed);
        self.background_disabled.store(removed, Ordering::Release);
        let state = read_state_at(&self.state_dir)?;
        Ok(self.build_status(tombstone.as_ref(), &state))
    }

    /// Perform an explicit GitHub latest-release check.
    ///
    /// Fails closed with [`RepoUpdaterError::Removed`] (`410 Gone`) and **zero**
    /// transport invocations if the tombstone is present (or [`RepoUpdaterError::StoreUnavailable`]
    /// if the tombstone/state dir is corrupt or redirected).
    ///
    /// Releases `self.lock` across the blocking transport call and re-checks the
    /// tombstone under the lock before persisting state so concurrent `remove()`
    /// never blocks behind a slow network call.
    pub fn check(&self, now: DateTime<Utc>) -> Result<UpdaterStatus, RepoUpdaterError> {
        let url = {
            let _guard = self.lock_guard();
            self.ensure_not_removed_locked()?;
            self.ensure_managed_updates()?;
            let url = self.releases_latest_url();
            if !validate_github_release_url(&url) {
                return Err(RepoUpdaterError::InvalidInput("invalid repository slug".into()));
            }
            url
        };

        let response = self
            .transport
            .get_latest_release(&url)
            .map_err(RepoUpdaterError::UpstreamUnavailable)?;
        match response.status {
            HTTP_STATUS_OK => {}
            HTTP_STATUS_NOT_FOUND => return Err(RepoUpdaterError::ReleaseNotFound),
            HTTP_STATUS_TOO_MANY_REQUESTS => return Err(RepoUpdaterError::RateLimited),
            other => {
                return Err(RepoUpdaterError::UpstreamUnavailable(format!(
                    "unexpected GitHub HTTP status {other}"
                )));
            }
        }

        let parsed = parse_github_release(&response.body)?;
        let _guard = self.lock_guard();
        self.ensure_not_removed_locked()?;
        let mut state = read_state_at(&self.state_dir)?;
        state.latest_version = Some(parsed.version);
        state.last_checked_at = Some(now.to_rfc3339_opts(SecondsFormat::Secs, true));
        state.release_url = parsed.html_url;
        write_state_at(&self.state_dir, &state)?;
        Ok(self.build_status(None, &state))
    }

    fn ensure_not_removed_locked(&self) -> Result<(), RepoUpdaterError> {
        let tombstone = match read_tombstone_at(&self.state_dir) {
            Ok(t) => t,
            Err(err) => {
                self.background_disabled.store(true, Ordering::Release);
                return Err(err);
            }
        };
        if tombstone.as_ref().is_some_and(|t| t.removed) {
            self.background_disabled.store(true, Ordering::Release);
            return Err(RepoUpdaterError::Removed);
        }
        if self.background_disabled.load(Ordering::Acquire) {
            return Err(RepoUpdaterError::Removed);
        }
        Ok(())
    }

    /// Execute a background update check only if the updater has not been removed.
    ///
    /// Returns `Ok(None)` with **zero** network calls whenever the updater is removed
    /// (including after restart or when the tombstone is corrupt/redirected).
    pub fn background_check(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<UpdaterStatus>, RepoUpdaterError> {
        if self.is_removed() {
            return Ok(None);
        }
        match self.check(now) {
            Ok(status) => Ok(Some(status)),
            Err(RepoUpdaterError::Removed | RepoUpdaterError::Managed) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// 1-button complete removal:
    /// 1. Atomically writes `<state_dir>/updater-removed.json` (`removed: true`, `removed_at`).
    /// 2. Clears any persisted update schedule entry from live or persisted `schedules.json`.
    /// 3. Permanently disables all background update checks until explicit [`Self::restore`].
    pub fn remove(
        &self,
        schedules: Option<&ScheduleAccess>,
        now: DateTime<Utc>,
    ) -> Result<UpdaterRemoveResult, RepoUpdaterError> {
        // Disable background checks immediately before acquiring the lock so
        // concurrent checks fail closed and removal is never blocked behind curl.
        self.background_disabled.store(true, Ordering::Release);
        let _guard = self.lock_guard();
        ensure_dir_no_reparse(&self.state_dir)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;

        let tombstone_path = self.tombstone_path();
        // Fail closed if the tombstone path itself is a symlink/reparse point or directory.
        let _ = regular_exists_no_follow(&tombstone_path)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;

        let removed_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let tombstone = UpdaterTombstone {
            removed: true,
            removed_at: removed_at.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&tombstone)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
        atomic(&tombstone_path, &bytes, None)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;

        let deleted_schedule_ids = clear_updater_schedules(&self.state_dir, schedules)?;
        let state = read_state_at(&self.state_dir).unwrap_or_default();
        let rollback_sha = effective_rollback_sha(&state);
        let rollback_binary_sha256 = read_rollback_binary_sha256(self.install_dir.as_deref());

        Ok(UpdaterRemoveResult {
            schema_version: SCHEMA_VERSION,
            ok: true,
            enabled: false,
            removed: true,
            removed_at,
            cleared_schedules: deleted_schedule_ids.len(),
            deleted_schedule_ids,
            repo: self.repo.clone(),
            current_version: self.current_version.clone(),
            latest_version: state.latest_version,
            last_checked_at: state.last_checked_at,
            rollback_sha,
            rollback_binary_sha256,
        })
    }

    /// Explicit opt-in restore: removes `<state_dir>/updater-removed.json` and
    /// allows checks subject to managed policy. Performs zero network calls itself.
    pub fn restore(&self) -> Result<UpdaterRestoreResult, RepoUpdaterError> {
        let _guard = self.lock_guard();
        verify_dir_no_reparse(&self.state_dir)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
        let tombstone_path = self.tombstone_path();
        if regular_exists_no_follow(&tombstone_path)
            .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?
        {
            remove_if_present(&tombstone_path)
                .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
        }
        self.background_disabled.store(false, Ordering::Release);

        let state = read_state_at(&self.state_dir)?;
        let rollback_sha = effective_rollback_sha(&state);
        let rollback_binary_sha256 = read_rollback_binary_sha256(self.install_dir.as_deref());

        Ok(UpdaterRestoreResult {
            schema_version: SCHEMA_VERSION,
            ok: true,
            enabled: self.background_checks_enabled(),
            removed: false,
            repo: self.repo.clone(),
            current_version: self.current_version.clone(),
            latest_version: state.latest_version,
            last_checked_at: state.last_checked_at,
            rollback_sha,
            rollback_binary_sha256,
        })
    }

    /// Persist or clear the recorded rollback SHA in `<state_dir>/updater-state.json`.
    pub fn set_rollback_sha(&self, sha: Option<&str>) -> Result<(), RepoUpdaterError> {
        let normalized = match sha {
            None => None,
            Some(raw) => {
                let trimmed = raw.trim();
                if !validate_rollback_sha(trimmed) {
                    return Err(RepoUpdaterError::InvalidInput("invalid rollback_sha".into()));
                }
                Some(trimmed.to_owned())
            }
        };
        let _guard = self.lock_guard();
        let mut state = read_state_at(&self.state_dir)?;
        state.rollback_sha = normalized;
        write_state_at(&self.state_dir, &state)
    }

    fn lock_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn build_status(
        &self,
        tombstone: Option<&UpdaterTombstone>,
        state: &PersistedUpdaterState,
    ) -> UpdaterStatus {
        let removed = tombstone.is_some_and(|t| t.removed);
        let removed_at = if removed {
            tombstone.map(|t| t.removed_at.clone())
        } else {
            None
        };
        let update_available = state
            .latest_version
            .as_deref()
            .and_then(|latest| compute_update_available(&self.current_version, latest));
        UpdaterStatus {
            schema_version: SCHEMA_VERSION,
            enabled: !removed && self.ensure_managed_updates().is_ok(),
            removed,
            repo: self.repo.clone(),
            current_version: self.current_version.clone(),
            latest_version: state.latest_version.clone(),
            last_checked_at: state.last_checked_at.clone(),
            rollback_sha: effective_rollback_sha(state),
            rollback_binary_sha256: read_rollback_binary_sha256(self.install_dir.as_deref()),
            removed_at,
            update_available,
            release_url: state.release_url.clone(),
        }
    }
}

fn read_tombstone_at(state_dir: &Path) -> Result<Option<UpdaterTombstone>, RepoUpdaterError> {
    verify_dir_no_reparse(state_dir)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let path = state_dir.join(UPDATER_TOMBSTONE_FILE_NAME);
    let exists = regular_exists_no_follow(&path)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    if !exists {
        return Ok(None);
    }
    let bytes = storage_read(&path, MAX_TOMBSTONE_FILE_BYTES)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let limits = Limits {
        max_bytes: MAX_TOMBSTONE_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits)
        .map_err(|_| RepoUpdaterError::StoreUnavailable("corrupt updater tombstone".into()))?;
    let tombstone: UpdaterTombstone = serde_json::from_value(value)
        .map_err(|_| RepoUpdaterError::StoreUnavailable("invalid updater tombstone schema".into()))?;
    Ok(Some(tombstone))
}

fn read_state_at(state_dir: &Path) -> Result<PersistedUpdaterState, RepoUpdaterError> {
    verify_dir_no_reparse(state_dir)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let path = state_dir.join(UPDATER_STATE_FILE_NAME);
    let exists = regular_exists_no_follow(&path)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    if !exists {
        return Ok(PersistedUpdaterState::default());
    }
    let bytes = storage_read(&path, MAX_UPDATER_STATE_FILE_BYTES)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let limits = Limits {
        max_bytes: MAX_UPDATER_STATE_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(&bytes, limits)
        .map_err(|_| RepoUpdaterError::StoreUnavailable("corrupt updater state".into()))?;
    let state: PersistedUpdaterState = serde_json::from_value(value)
        .map_err(|_| RepoUpdaterError::StoreUnavailable("invalid updater state schema".into()))?;
    if state.schema_version != UPDATER_STATE_SCHEMA_VERSION {
        return Err(RepoUpdaterError::StoreUnavailable(
            "unsupported updater state schema_version".into(),
        ));
    }
    Ok(state)
}

fn write_state_at(state_dir: &Path, state: &PersistedUpdaterState) -> Result<(), RepoUpdaterError> {
    ensure_dir_no_reparse(state_dir)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))?;
    atomic(&state_dir.join(UPDATER_STATE_FILE_NAME), &bytes, None)
        .map_err(|e| RepoUpdaterError::StoreUnavailable(e.to_string()))
}

fn effective_rollback_sha(state: &PersistedUpdaterState) -> Option<String> {
    state
        .rollback_sha
        .as_deref()
        .filter(|sha| validate_rollback_sha(sha))
        .map(ToOwned::to_owned)
}

fn read_rollback_binary_sha256(install_dir: Option<&Path>) -> Option<String> {
    let install_dir = install_dir?;
    verify_dir_no_reparse(install_dir).ok()?;
    let journal_path = install_dir.join(UPDATER_PENDING_JOURNAL_FILE_NAME);
    if !regular_exists_no_follow(&journal_path).ok()? {
        return None;
    }
    let bytes = storage_read(&journal_path, UPDATER_PENDING_JOURNAL_LIMIT_BYTES).ok()?;
    let value = parse_strict(
        &bytes,
        Limits {
            max_bytes: UPDATER_PENDING_JOURNAL_LIMIT_BYTES,
            ..Limits::default()
        },
    )
    .ok()?;
    value
        .get("original_sha256")
        .and_then(Value::as_str)
        .filter(|sha| validate_rollback_sha(sha))
        .map(ToOwned::to_owned)
}

fn delete_updater_schedules_in_store(
    store: &ScheduleStore,
) -> Result<Vec<String>, RepoUpdaterError> {
    let records = store
        .list()
        .map_err(|e| RepoUpdaterError::ScheduleCleanupFailed(e.to_string()))?;
    let mut deleted_ids = Vec::new();
    for record in records {
        if is_updater_schedule(&record) {
            store
                .delete(&record.id)
                .map_err(|e| RepoUpdaterError::ScheduleCleanupFailed(e.to_string()))?;
            deleted_ids.push(record.id);
        }
    }
    Ok(deleted_ids)
}

fn clear_updater_schedules(
    state_dir: &Path,
    schedules: Option<&ScheduleAccess>,
) -> Result<Vec<String>, RepoUpdaterError> {
    if let Some(ScheduleAccess::Ready(service)) = schedules {
        return delete_updater_schedules_in_store(service.store());
    }
    let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
    let exists = regular_exists_no_follow(&schedules_path)
        .map_err(|e| RepoUpdaterError::ScheduleCleanupFailed(e.to_string()))?;
    if !exists {
        return Ok(Vec::new());
    }
    let store = ScheduleStore::open(&schedules_path)
        .map_err(|e| RepoUpdaterError::ScheduleCleanupFailed(e.to_string()))?;
    delete_updater_schedules_in_store(&store)
}

/// Which `/v1/updater/*` endpoint is being handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdaterRoute {
    Status,
    Check,
    Remove,
    Restore,
}

fn require_empty_or_empty_object_body(body: &[u8]) -> Result<(), Response> {
    if body.is_empty() {
        return Ok(());
    }
    let limits = Limits {
        max_bytes: MAX_UPDATER_BODY_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(HTTP_STATUS_BAD_REQUEST, "invalid_json"))?;
    match value {
        Value::Object(fields) if fields.is_empty() => Ok(()),
        _ => Err(error(HTTP_STATUS_BAD_REQUEST, "invalid_request")),
    }
}

fn map_updater_error(err: RepoUpdaterError) -> Response {
    match err {
        RepoUpdaterError::Managed => error(403, "managed_updates_disabled"),
        RepoUpdaterError::Removed => error(HTTP_STATUS_GONE, "updater_removed"),
        RepoUpdaterError::StoreUnavailable(_) => {
            error(HTTP_STATUS_SERVICE_UNAVAILABLE, "updater_store_unavailable")
        }
        RepoUpdaterError::InvalidInput(_) => error(HTTP_STATUS_BAD_REQUEST, "invalid_request"),
        RepoUpdaterError::ReleaseNotFound => error(HTTP_STATUS_NOT_FOUND, "release_not_found"),
        RepoUpdaterError::RateLimited => {
            error(HTTP_STATUS_TOO_MANY_REQUESTS, "upstream_rate_limited")
        }
        RepoUpdaterError::UpstreamUnavailable(_) => {
            error(HTTP_STATUS_BAD_GATEWAY, "updater_upstream_unavailable")
        }
        RepoUpdaterError::InvalidReleasePayload(_) => {
            error(HTTP_STATUS_BAD_GATEWAY, "invalid_release_payload")
        }
        RepoUpdaterError::ScheduleCleanupFailed(_) => error(
            HTTP_STATUS_SERVICE_UNAVAILABLE,
            "updater_schedule_cleanup_failed",
        ),
    }
}

/// Handle `/v1/updater/{status,check,remove,restore}` after bearer-auth preflight.
pub(crate) fn respond_updater(
    route: UpdaterRoute,
    head: &Head<'_>,
    updater: Option<&Arc<RepoUpdater>>,
    schedules: Option<&ScheduleAccess>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(HTTP_STATUS_BAD_REQUEST, "unknown_query_parameter");
    }
    match route {
        UpdaterRoute::Status => {
            if !matches!(head.method, "GET" | "HEAD") {
                return error_with_allow(
                    HTTP_STATUS_METHOD_NOT_ALLOWED,
                    "method_not_allowed",
                    Some("GET, HEAD"),
                );
            }
        }
        UpdaterRoute::Check | UpdaterRoute::Remove | UpdaterRoute::Restore => {
            if head.method != "POST" {
                return error_with_allow(
                    HTTP_STATUS_METHOD_NOT_ALLOWED,
                    "method_not_allowed",
                    Some("POST"),
                );
            }
            if let Err(resp) = require_empty_or_empty_object_body(head.body) {
                return resp;
            }
        }
    }
    let Some(updater) = updater else {
        return error(HTTP_STATUS_SERVICE_UNAVAILABLE, "endpoint_unavailable");
    };
    match route {
        UpdaterRoute::Status => match updater.status() {
            Ok(status) => json_response(HTTP_STATUS_OK, &json!(status)),
            Err(err) => map_updater_error(err),
        },
        UpdaterRoute::Check => match updater.check(now) {
            Ok(status) => json_response(HTTP_STATUS_OK, &json!(status)),
            Err(err) => map_updater_error(err),
        },
        UpdaterRoute::Remove => match updater.remove(schedules, now) {
            Ok(result) => json_response(HTTP_STATUS_OK, &json!(result)),
            Err(err) => map_updater_error(err),
        },
        UpdaterRoute::Restore => match updater.restore() {
            Ok(result) => json_response(HTTP_STATUS_OK, &json!(result)),
            Err(err) => map_updater_error(err),
        },
    }
}

#[cfg(test)]
mod transport_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{
            BearerToken, LoopbackServer, Snapshot, route_with_repo_updater,
            route_with_repo_updater_and_schedules,
        },
        schedules::{CreateScheduleRequest, RecordOnlyDispatcher, ScheduleCadence, ScheduleService},
        storage::tests::{RedirectFixture, temp_root},
    };
    use std::{
        fs,
        io::{Read, Write},
        net::TcpStream,
        sync::{Condvar, atomic::AtomicUsize},
    };

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn bearer() -> BearerToken {
        BearerToken::new(TOKEN).unwrap()
    }

    fn snap_values() -> (Value, Value) {
        (json!({"snapshot_at": "2026-12-09T00:00:00Z"}), json!({}))
    }

    fn at_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn req_bytes(method: &str, target: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut raw =
            format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n").into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    fn auth_hdr() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn parsed_body(resp: &Response) -> Value {
        serde_json::from_slice(&resp.body).unwrap()
    }

    fn seed_schedule_with_id(
        schedules_path: &Path,
        id: &str,
        name: &str,
        prompt: &str,
        now_ms: i64,
    ) -> ScheduleRecord {
        let created = {
            let store = ScheduleStore::open(schedules_path).unwrap();
            store
                .create(
                    CreateScheduleRequest {
                        monitor: None,
                        read_only: false, target_node: None,
                        route: Default::default(),
                        actions_mode: Default::default(),
                        backlog_repo: None,
                        core_id: None,
                        name: name.into(),
                        prompt: prompt.into(),
                        cadence: ScheduleCadence::Interval {
                            interval_secs: 3600,
                        },
                        category: None,
                        execution_mode: crate::schedules::ExecutionMode::Direct,
                        use_schedule_provider: false,
                        target_thread_id: None,
                        provider: None,
                        model: None,
                        compute: None,
                        reasoning_effort: None,
                        max_iterations: None,
                        status: None,
                        timezone: None,
                    },
                    now_ms,
                )
                .unwrap()
        };
        let mut persisted: Value =
            serde_json::from_slice(&fs::read(schedules_path).unwrap()).unwrap();
        let items = persisted["items"].as_array_mut().unwrap();
        let entry = items
            .iter_mut()
            .find(|item| item["id"] == created.id)
            .unwrap();
        entry["id"] = Value::String(id.into());
        let updated: ScheduleRecord = serde_json::from_value(entry.clone()).unwrap();
        fs::write(schedules_path, serde_json::to_vec_pretty(&persisted).unwrap()).unwrap();
        updated
    }

    struct CountingTransport {
        calls: AtomicUsize,
        last_url: Mutex<Option<String>>,
        response: Mutex<Result<TransportResponse, String>>,
    }

    impl CountingTransport {
        fn ok_release(tag_name: &str) -> Arc<Self> {
            let body = serde_json::to_vec(&json!({
                "tag_name": tag_name,
                "name": format!("Orbis {tag_name}"),
                "html_url": format!("https://github.com/AriJaeKim/orbis/releases/tag/{tag_name}"),
                "draft": false,
                "prerelease": false,
            }))
            .unwrap();
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                last_url: Mutex::new(None),
                response: Mutex::new(Ok(TransportResponse { status: 200, body })),
            })
        }

        fn with_response(res: Result<TransportResponse, String>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                last_url: Mutex::new(None),
                response: Mutex::new(res),
            })
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn last_url(&self) -> Option<String> {
            self.last_url.lock().unwrap().clone()
        }
    }

    impl GitHubReleaseTransport for CountingTransport {
        fn get_latest_release(&self, url: &str) -> Result<TransportResponse, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_url.lock().unwrap() = Some(url.to_owned());
            self.response.lock().unwrap().clone()
        }
    }

    #[test]
    fn status_returns_defaults_without_network_or_file_writes() {
        let root = temp_root("fw-repo-updater-defaults");
        let state_dir = root.join("state");
        let transport = CountingTransport::ok_release("v0.2.0");
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s,
            providers: &l,
        };

        let resp = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(resp.status, 200);
        let body = parsed_body(&resp);
        assert_eq!(body["schema_version"], SCHEMA_VERSION);
        assert_eq!(body["enabled"], true);
        assert_eq!(body["removed"], false);
        assert_eq!(body["repo"], DEFAULT_UPDATER_REPO);
        assert_eq!(body["current_version"], env!("CARGO_PKG_VERSION"));
        assert!(body["latest_version"].is_null());
        assert!(body["last_checked_at"].is_null());
        assert!(body["rollback_sha"].is_null());
        assert_eq!(transport.call_count(), 0);
        assert!(!updater.tombstone_path().exists());
        assert!(!updater.state_path().exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn managed_updater_rejects_off_and_unavailable_before_transport() {
        let root = temp_root("managed-updater");
        let transport = CountingTransport::ok_release("v0.4.2");
        let mut updater = RepoUpdater::with_transport(&root, transport.clone());
        updater.policy_path = root.join("policy.json");
        std::fs::write(&updater.policy_path, r#"{"schema_version":1,"organization":"Org","limits":{"updates":{"mode":"off"}}}"#).unwrap();
        assert!(!updater.background_checks_enabled());
        assert!(updater.background_check(at_now()).unwrap().is_none());
        assert!(matches!(updater.check(at_now()), Err(RepoUpdaterError::Managed)));
        updater.remove(None, at_now()).unwrap();
        let restored = updater.restore().unwrap();
        assert!(!restored.removed && !restored.enabled);
        let status = updater.status().unwrap();
        assert!(!status.removed && !status.enabled);
        std::fs::write(&updater.policy_path, "{bad").unwrap();
        assert!(matches!(updater.check(at_now()), Err(RepoUpdaterError::StoreUnavailable(_))));
        assert_eq!(transport.call_count(), 0);
    }

    #[test]
    fn check_parses_latest_release_persists_state_and_hits_github_url() {
        let root = temp_root("fw-repo-updater-check");
        let state_dir = root.join("state");
        let transport = CountingTransport::ok_release("v0.4.2");
        let updater = Arc::new(
            RepoUpdater::with_transport(&state_dir, transport.clone())
                .with_repo_and_version(DEFAULT_UPDATER_REPO, "0.1.0"),
        );
        let rollback = "0123456789abcdef0123456789abcdef01234567";
        updater.set_rollback_sha(Some(rollback)).unwrap();
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s,
            providers: &l,
        };

        let resp = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(resp.status, 200);
        assert_eq!(transport.call_count(), 1);
        assert_eq!(
            transport.last_url().as_deref(),
            Some(GITHUB_RELEASES_LATEST_URL)
        );
        let body = parsed_body(&resp);
        assert_eq!(body["enabled"], true);
        assert_eq!(body["removed"], false);
        assert_eq!(body["repo"], DEFAULT_UPDATER_REPO);
        assert_eq!(body["current_version"], "0.1.0");
        assert_eq!(body["latest_version"], "0.4.2");
        assert_eq!(body["last_checked_at"], "2026-12-09T12:00:00Z");
        assert_eq!(body["rollback_sha"], rollback);
        assert_eq!(body["update_available"], true);
        assert_eq!(
            body["release_url"],
            "https://github.com/AriJaeKim/orbis/releases/tag/v0.4.2"
        );

        // Fresh RepoUpdater instance (simulating daemon restart) reads persisted metadata.
        let reloaded = Arc::new(RepoUpdater::with_transport(
            &state_dir,
            CountingTransport::ok_release("v9.9.9"),
        ));
        let status_resp = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&reloaded),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(status_resp.status, 200);
        let status_body = parsed_body(&status_resp);
        assert_eq!(status_body["latest_version"], "0.4.2");
        assert_eq!(status_body["last_checked_at"], "2026-12-09T12:00:00Z");
        assert_eq!(status_body["rollback_sha"], rollback);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remove_writes_tombstone_clears_update_schedules_and_blocks_all_network_calls() {
        let root = temp_root("fw-repo-updater-remove");
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).unwrap();

        // Seed schedules store with an updater-owned schedule and an unrelated user schedule.
        let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
        let now_ms = at_now().timestamp_millis();
        let updater_sched = seed_schedule_with_id(
            &schedules_path,
            "fw-updater",
            "Fleet-Watch auto-update check",
            "Run POST /v1/updater/check daily",
            now_ms,
        );
        let schedule_store = ScheduleStore::open(&schedules_path).unwrap();
        let keep_sched = schedule_store
            .create(
                CreateScheduleRequest {
                    monitor: None,
                    read_only: false, target_node: None,
                    route: Default::default(),
                    actions_mode: Default::default(),
                    backlog_repo: None,
                    core_id: None,
                    name: "Morning pacing digest".into(),
                    prompt: "Summarize provider pacing".into(),
                    cadence: ScheduleCadence::Interval {
                        interval_secs: 3600,
                    },
                    category: None,
                    execution_mode: crate::schedules::ExecutionMode::Direct,
                    use_schedule_provider: false,
                    target_thread_id: None,
                    provider: None,
                    model: None,
                    compute: None,
                    reasoning_effort: None,
                    max_iterations: None,
                    status: None,
                    timezone: None,
                },
                now_ms,
            )
            .unwrap();
        let schedules = ScheduleAccess::Ready(Arc::new(ScheduleService::new(
            schedule_store,
            Box::new(RecordOnlyDispatcher),
        )));

        let transport = CountingTransport::ok_release("v0.5.0");
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s,
            providers: &l,
        };

        // 1-button complete removal.
        let remove_resp = route_with_repo_updater_and_schedules(
            &req_bytes("POST", UPDATER_REMOVE_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&schedules),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(remove_resp.status, 200);
        let remove_body = parsed_body(&remove_resp);
        assert_eq!(remove_body["ok"], true);
        assert_eq!(remove_body["enabled"], false);
        assert_eq!(remove_body["removed"], true);
        assert_eq!(remove_body["removed_at"], "2026-12-09T12:00:00Z");
        assert_eq!(remove_body["cleared_schedules"], 1);
        assert_eq!(remove_body["deleted_schedule_ids"], json!(["fw-updater"]));
        assert_eq!(transport.call_count(), 0);

        // Tombstone persisted atomically at <state_dir>/updater-removed.json.
        let tombstone_raw = fs::read(updater.tombstone_path()).unwrap();
        let tombstone: UpdaterTombstone = serde_json::from_slice(&tombstone_raw).unwrap();
        assert_eq!(
            tombstone,
            UpdaterTombstone {
                removed: true,
                removed_at: "2026-12-09T12:00:00Z".into(),
            }
        );

        // Updater schedule cleared while unrelated schedule remains intact.
        let remaining = schedules.service().unwrap().store().list().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, keep_sched.id);
        assert_ne!(remaining[0].id, updater_sched.id);

        // POST /v1/updater/check MUST return 410 Gone (updater_removed) with ZERO network calls.
        let check_resp = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(check_resp.status, 410);
        assert!(
            String::from_utf8_lossy(&check_resp.to_bytes())
                .starts_with("HTTP/1.1 410 Gone\r\n")
        );
        let check_body = parsed_body(&check_resp);
        assert_eq!(check_body["error"]["code"], "updater_removed");
        assert_eq!(transport.call_count(), 0);

        // Background checks MUST also perform ZERO network calls.
        assert!(!updater.background_checks_enabled());
        assert_eq!(updater.background_check(at_now()).unwrap(), None);
        assert_eq!(transport.call_count(), 0);

        // Simulated daemon restart with a brand-new RepoUpdater instance & fresh transport.
        let restart_transport = CountingTransport::ok_release("v0.9.0");
        let restarted = Arc::new(RepoUpdater::with_transport(
            &state_dir,
            restart_transport.clone(),
        ));
        assert!(restarted.is_removed());
        assert!(!restarted.background_checks_enabled());
        assert_eq!(restarted.background_check(at_now()).unwrap(), None);

        let restart_status = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&restarted),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(restart_status.status, 200);
        let restart_status_body = parsed_body(&restart_status);
        assert_eq!(restart_status_body["enabled"], false);
        assert_eq!(restart_status_body["removed"], true);
        assert_eq!(restart_status_body["removed_at"], "2026-12-09T12:00:00Z");

        let restart_check = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&restarted),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(restart_check.status, 410);
        assert_eq!(parsed_body(&restart_check)["error"]["code"], "updater_removed");
        assert_eq!(restart_transport.call_count(), 0);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remove_clears_persisted_schedules_file_even_when_scheduler_disabled() {
        let root = temp_root("fw-repo-updater-disk-sched");
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
        let now_ms = at_now().timestamp_millis();
        seed_schedule_with_id(
            &schedules_path,
            "fw-repo-updater",
            "Auto Update",
            "Check for fleet-watch updates",
            now_ms,
        );
        let disk_store = ScheduleStore::open(&schedules_path).unwrap();
        disk_store
            .create(
                CreateScheduleRequest {
                    monitor: None,
                    read_only: false, target_node: None,
                    route: Default::default(),
                    actions_mode: Default::default(),
                    backlog_repo: None,
                    core_id: None,
                    name: "Backup".into(),
                    prompt: "Back up state".into(),
                    cadence: ScheduleCadence::Interval {
                        interval_secs: 3600,
                    },
                    category: None,
                    execution_mode: crate::schedules::ExecutionMode::Direct,
                    use_schedule_provider: false,
                    target_thread_id: None,
                    provider: None,
                    model: None,
                    compute: None,
                    reasoning_effort: None,
                    max_iterations: None,
                    status: None,
                    timezone: None,
                },
                now_ms,
            )
            .unwrap();
        drop(disk_store);

        let updater = RepoUpdater::with_transport(&state_dir, CountingTransport::ok_release("v0.2.0"));
        let res = updater.remove(None, at_now()).unwrap();
        assert_eq!(res.cleared_schedules, 1);
        assert_eq!(res.deleted_schedule_ids, vec!["fw-repo-updater".to_string()]);

        let reopened = ScheduleStore::open(state_dir.join(SCHEDULES_FILE_NAME)).unwrap();
        let items = reopened.list().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "Backup");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn restore_removes_tombstone_and_reenables_checks() {
        let root = temp_root("fw-repo-updater-restore");
        let state_dir = root.join("state");
        let transport = CountingTransport::ok_release("v0.6.0");
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s,
            providers: &l,
        };

        // Remove -> check blocked (410, 0 calls).
        let rm = route_with_repo_updater(
            &req_bytes("POST", UPDATER_REMOVE_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(rm.status, 200);
        assert!(updater.tombstone_path().exists());

        let blocked = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(blocked.status, 410);
        assert_eq!(transport.call_count(), 0);

        // Explicit opt-in restore (0 network calls on restore itself).
        let restored = route_with_repo_updater(
            &req_bytes("POST", UPDATER_RESTORE_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(restored.status, 200);
        let restored_body = parsed_body(&restored);
        assert_eq!(restored_body["ok"], true);
        assert_eq!(restored_body["enabled"], true);
        assert_eq!(restored_body["removed"], false);
        assert!(!updater.tombstone_path().exists());
        assert_eq!(transport.call_count(), 0);

        // Subsequent check succeeds and invokes transport once.
        let after_restore = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(after_restore.status, 200);
        let after_body = parsed_body(&after_restore);
        assert_eq!(after_body["enabled"], true);
        assert_eq!(after_body["removed"], false);
        assert_eq!(after_body["latest_version"], "0.6.0");
        assert_eq!(transport.call_count(), 1);

        // Background check is also re-enabled.
        assert!(updater.background_checks_enabled());
        assert!(updater.background_check(at_now()).unwrap().is_some());
        assert_eq!(transport.call_count(), 2);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn corrupt_or_redirected_tombstone_fails_closed_with_zero_network_calls() {
        let root = temp_root("fw-repo-updater-corrupt");
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(state_dir.join(UPDATER_TOMBSTONE_FILE_NAME), b"{not json").unwrap();

        let transport = CountingTransport::ok_release("v0.7.0");
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
        assert!(updater.is_removed());
        assert!(!updater.background_checks_enabled());
        assert_eq!(updater.background_check(at_now()).unwrap(), None);

        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s,
            providers: &l,
        };
        let status_resp = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(status_resp.status, 503);
        assert_eq!(
            parsed_body(&status_resp)["error"]["code"],
            "updater_store_unavailable"
        );

        let check_resp = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(check_resp.status, 503);
        assert_eq!(transport.call_count(), 0);
        let _ = fs::remove_dir_all(root);

        // Redirected state directory also fails closed with zero network calls.
        let redirect = RedirectFixture::new("fw-repo-updater-redirect");
        let redir_transport = CountingTransport::ok_release("v0.8.0");
        let redir_updater = RepoUpdater::with_transport(&redirect.link, redir_transport.clone());
        assert!(redir_updater.is_removed());
        assert!(redir_updater.check(at_now()).is_err());
        assert!(redir_updater.remove(None, at_now()).is_err());
        assert_eq!(redir_transport.call_count(), 0);
    }

    #[test]
    fn release_parsing_handles_valid_draft_malformed_and_upstream_errors() {
        // Valid with v-prefix and html_url.
        let parsed = parse_github_release(
            br#"{"tag_name":"v1.2.3","html_url":"https://github.com/AriJaeKim/orbis/releases/tag/v1.2.3","draft":false}"#,
        )
        .unwrap();
        assert_eq!(parsed.tag_name, "v1.2.3");
        assert_eq!(parsed.version, "1.2.3");
        assert_eq!(
            parsed.html_url.as_deref(),
            Some("https://github.com/AriJaeKim/orbis/releases/tag/v1.2.3")
        );
        assert_eq!(compute_update_available("0.1.0", &parsed.version), Some(true));
        assert_eq!(compute_update_available("1.2.3", &parsed.version), Some(false));
        assert_eq!(compute_update_available("2.0.0", &parsed.version), Some(false));

        // Rejects non-GitHub html_url by dropping it, keeps valid tag.
        let untrusted_url = parse_github_release(
            br#"{"tag_name":"1.3.0","html_url":"https://evil.example/payload"}"#,
        )
        .unwrap();
        assert_eq!(untrusted_url.version, "1.3.0");
        assert!(untrusted_url.html_url.is_none());

        // Rejects draft release and missing tag_name.
        assert!(parse_github_release(br#"{"tag_name":"v1.4.0","draft":true}"#).is_err());
        assert!(parse_github_release(br#"{"name":"no tag"}"#).is_err());
        assert!(parse_github_release(br#"{"tag_name":"bad tag with spaces"}"#).is_err());
        assert!(parse_github_release(b"not-json").is_err());

        // Upstream 404 / 429 / 500 map to distinct HTTP responses.
        let root = temp_root("fw-repo-updater-upstream");
        let state_dir = root.join("state");
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s,
            providers: &l,
        };

        for (upstream_status, expected_status, expected_code) in [
            (404u16, 404u16, "release_not_found"),
            (429, 429, "upstream_rate_limited"),
            (500, 502, "updater_upstream_unavailable"),
        ] {
            let transport = CountingTransport::with_response(Ok(TransportResponse {
                status: upstream_status,
                body: b"{}".to_vec(),
            }));
            let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport));
            let resp = route_with_repo_updater(
                &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
                &snap,
                Some(&updater),
                Some(&bearer()),
                at_now(),
            );
            assert_eq!(resp.status, expected_status);
            assert_eq!(parsed_body(&resp)["error"]["code"], expected_code);
        }

        // URL validator and curl status trailer parser.
        assert!(validate_github_release_url(GITHUB_RELEASES_LATEST_URL));
        assert!(!validate_github_release_url("http://api.github.com/repos/AriJaeKim/orbis/releases/latest"));
        assert!(!validate_github_release_url("https://evil.example/repos/AriJaeKim/orbis/releases/latest"));
        assert!(!validate_github_release_url("https://api.github.com/repos/a/b/c/releases/latest"));
        let split = split_curl_status_trailer(b"{\"tag_name\":\"v0.2.0\"}\n200\n").unwrap();
        assert_eq!(split.status, 200);
        assert_eq!(split.body, b"{\"tag_name\":\"v0.2.0\"}");
        assert!(split_curl_status_trailer(b"no-newline-status").is_err());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn updater_routes_enforce_auth_methods_and_loopback_server_roundtrip() {
        let root = temp_root("fw-repo-updater-http");
        let state_dir = root.join("state");
        let transport = CountingTransport::ok_release("v0.3.0");
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s,
            providers: &l,
        };

        // Missing or wrong token rejected with 401 before touching transport.
        for (method, path) in [
            ("GET", UPDATER_STATUS_PATH),
            ("POST", UPDATER_CHECK_PATH),
            ("POST", UPDATER_REMOVE_PATH),
            ("POST", UPDATER_RESTORE_PATH),
        ] {
            let unauth = route_with_repo_updater(
                &req_bytes(method, path, "", b""),
                &snap,
                Some(&updater),
                Some(&bearer()),
                at_now(),
            );
            assert_eq!(unauth.status, 401);
            let no_cfg = route_with_repo_updater(
                &req_bytes(method, path, "", b""),
                &snap,
                Some(&updater),
                None,
                at_now(),
            );
            assert_eq!(no_cfg.status, 401);
        }

        // Wrong methods get 405 Method Not Allowed.
        assert_eq!(
            route_with_repo_updater(
                &req_bytes("POST", UPDATER_STATUS_PATH, &auth_hdr(), b""),
                &snap,
                Some(&updater),
                Some(&bearer()),
                at_now(),
            )
            .status,
            405
        );
        assert_eq!(
            route_with_repo_updater(
                &req_bytes("GET", UPDATER_CHECK_PATH, &auth_hdr(), b""),
                &snap,
                Some(&updater),
                Some(&bearer()),
                at_now(),
            )
            .status,
            405
        );
        assert_eq!(transport.call_count(), 0);

        // Real LoopbackServer end-to-end socket test: remove -> check returns HTTP/1.1 410 Gone.
        let server = LoopbackServer::bind(0, Some(bearer()))
            .unwrap()
            .with_repo_updater(Arc::clone(&updater));
        let addr = server.local_addr().unwrap();

        let send_http = |req: Vec<u8>| -> String {
            let mut client = TcpStream::connect(addr).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            client.write_all(&req).unwrap();
            let _ = client.shutdown(std::net::Shutdown::Write);
            let deadline = Instant::now() + Duration::from_secs(2);
            while !server.serve_one(&snap).unwrap() {
                assert!(Instant::now() < deadline, "server timed out");
                thread::sleep(Duration::from_millis(5));
            }
            let mut out = Vec::new();
            client.read_to_end(&mut out).unwrap();
            String::from_utf8(out).unwrap()
        };

        let rm_wire = send_http(req_bytes("POST", UPDATER_REMOVE_PATH, &auth_hdr(), b""));
        assert!(rm_wire.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(rm_wire.contains("\"removed\":true"));

        let check_wire = send_http(req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""));
        assert!(check_wire.starts_with("HTTP/1.1 410 Gone\r\n"));
        assert!(check_wire.contains("\"updater_removed\""));
        assert_eq!(transport.call_count(), 0);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remove_restore_idempotency_body_validation_and_pending_journal_rollback_sha() {
        let root = temp_root("fw-repo-updater-edge");
        let state_dir = root.join("state");
        let install_dir = root.join("install");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&install_dir).unwrap();
        let pending_sha = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        // A pending journal in state_dir MUST NOT be misreported as rollback_sha or rollback_binary_sha256.
        fs::write(
            state_dir.join(UPDATER_PENDING_JOURNAL_FILE_NAME),
            format!(r#"{{"original_sha256":"{pending_sha}"}}"#),
        )
        .unwrap();

        let transport = CountingTransport::ok_release("v0.2.0");
        let updater_no_install = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s,
            providers: &l,
        };

        let no_install_resp = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater_no_install),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(no_install_resp.status, 200);
        let no_install_body = parsed_body(&no_install_resp);
        assert!(no_install_body["rollback_sha"].is_null());
        assert!(no_install_body.get("rollback_binary_sha256").is_none());

        // When install_dir is explicitly configured, pending journal exposes rollback_binary_sha256
        // without conflating it with git commit rollback_sha.
        fs::write(
            install_dir.join(UPDATER_PENDING_JOURNAL_FILE_NAME),
            format!(r#"{{"original_sha256":"{pending_sha}"}}"#),
        )
        .unwrap();
        let updater = Arc::new(
            RepoUpdater::with_transport(&state_dir, transport.clone())
                .with_install_dir(&install_dir),
        );

        // GET and HEAD expose rollback_binary_sha256 from install_dir pending journal; HEAD omits body.
        let get_resp = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(get_resp.status, 200);
        let get_body = parsed_body(&get_resp);
        assert!(get_body["rollback_sha"].is_null());
        assert_eq!(get_body["rollback_binary_sha256"], pending_sha);

        let head_resp = route_with_repo_updater(
            &req_bytes("HEAD", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(head_resp.status, 200);
        assert!(head_resp.body.is_empty());

        // Query params and non-empty JSON bodies are rejected with 400.
        let bad_query = route_with_repo_updater(
            &req_bytes("GET", "/v1/updater/status?extra=1", &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(bad_query.status, 400);
        assert_eq!(
            parsed_body(&bad_query)["error"]["code"],
            "unknown_query_parameter"
        );

        let extra_body = b"{\"unexpected\":true}";
        let extra_hdr = format!("{}Content-Length: {}\r\n", auth_hdr(), extra_body.len());
        let bad_body = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &extra_hdr, extra_body),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(bad_body.status, 400);
        assert_eq!(parsed_body(&bad_body)["error"]["code"], "invalid_request");

        // Empty JSON object `{}` is accepted for POST endpoints, and remove/restore are idempotent.
        let empty_obj = b"{}";
        let empty_hdr = format!("{}Content-Length: {}\r\n", auth_hdr(), empty_obj.len());
        let rm1 = route_with_repo_updater(
            &req_bytes("POST", UPDATER_REMOVE_PATH, &empty_hdr, empty_obj),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        let rm2 = route_with_repo_updater(
            &req_bytes("POST", UPDATER_REMOVE_PATH, &empty_hdr, empty_obj),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(rm1.status, 200);
        assert_eq!(rm2.status, 200);
        assert_eq!(parsed_body(&rm2)["cleared_schedules"], 0);

        let rs1 = route_with_repo_updater(
            &req_bytes("POST", UPDATER_RESTORE_PATH, &empty_hdr, empty_obj),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        let rs2 = route_with_repo_updater(
            &req_bytes("POST", UPDATER_RESTORE_PATH, &empty_hdr, empty_obj),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(rs1.status, 200);
        assert_eq!(rs2.status, 200);
        assert_eq!(transport.call_count(), 0);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remove_preserves_lookalike_user_schedules() {
        let root = temp_root("fw-repo-updater-lookalike");
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
        let now_ms = at_now().timestamp_millis();

        seed_schedule_with_id(
            &schedules_path,
            "fw-updater",
            "Owned updater",
            "Run POST /v1/updater/check",
            now_ms,
        );
        seed_schedule_with_id(
            &schedules_path,
            "auto-updates-weekly",
            "Auto update docs",
            "Auto update docs weekly",
            now_ms,
        );
        seed_schedule_with_id(
            &schedules_path,
            "updater-custom",
            "Updater check notes",
            "Review repo_updater and /v1/updater/check docs",
            now_ms,
        );
        seed_schedule_with_id(
            &schedules_path,
            "fw-updater-notes",
            "Fleet-Watch update notes",
            "Summarize fw-updater release notes",
            now_ms,
        );

        let store = ScheduleStore::open(&schedules_path).unwrap();
        let access = ScheduleAccess::Ready(Arc::new(ScheduleService::new(
            store,
            Box::new(RecordOnlyDispatcher),
        )));
        let updater = RepoUpdater::with_transport(&state_dir, CountingTransport::ok_release("v0.2.0"));

        let res = updater.remove(Some(&access), at_now()).unwrap();
        assert_eq!(res.cleared_schedules, 1);
        assert_eq!(res.deleted_schedule_ids, vec!["fw-updater".to_string()]);

        let remaining_ids: Vec<String> = access
            .service()
            .unwrap()
            .store()
            .list()
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(
            remaining_ids,
            vec![
                "auto-updates-weekly".to_string(),
                "fw-updater-notes".to_string(),
                "updater-custom".to_string(),
            ]
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remove_does_not_block_behind_slow_check_and_prevents_stale_state_write() {
        struct BlockingTransport {
            state: Mutex<(bool, bool)>, // (entered, released)
            cvar: Condvar,
        }

        impl GitHubReleaseTransport for BlockingTransport {
            fn get_latest_release(&self, _url: &str) -> Result<TransportResponse, String> {
                let mut guard = self.state.lock().unwrap();
                guard.0 = true;
                self.cvar.notify_all();
                while !guard.1 {
                    guard = self.cvar.wait(guard).unwrap();
                }
                let body = serde_json::to_vec(&json!({
                    "tag_name": "v9.9.9",
                    "name": "Orbis v9.9.9",
                    "html_url": "https://github.com/AriJaeKim/orbis/releases/tag/v9.9.9",
                    "draft": false,
                    "prerelease": false,
                }))
                .unwrap();
                Ok(TransportResponse { status: 200, body })
            }
        }

        let root = temp_root("fw-repo-updater-concurrent");
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let transport = Arc::new(BlockingTransport {
            state: Mutex::new((false, false)),
            cvar: Condvar::new(),
        });
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));

        let updater_bg = Arc::clone(&updater);
        let handle = thread::spawn(move || updater_bg.check(at_now()));

        // Wait until check() is inside the blocking transport call (with lock released).
        {
            let mut guard = transport.state.lock().unwrap();
            while !guard.0 {
                guard = transport.cvar.wait(guard).unwrap();
            }
        }

        // remove() must complete immediately without waiting for the blocked transport.
        let remove_res = updater.remove(None, at_now()).unwrap();
        assert!(remove_res.removed);
        assert!(!remove_res.enabled);

        // Unblock the in-flight transport call; check() must re-check tombstone and fail with Removed.
        {
            let mut guard = transport.state.lock().unwrap();
            guard.1 = true;
            transport.cvar.notify_all();
        }

        let check_res = handle.join().unwrap();
        assert!(matches!(check_res, Err(RepoUpdaterError::Removed)));
        assert!(!updater.state_path().exists());

        let _ = fs::remove_dir_all(root);
    }
}
