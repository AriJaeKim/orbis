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
    release_channel::{self, ReleaseChannel},
    schedules::{SCHEDULES_FILE_NAME, ScheduleAccess, ScheduleRecord, ScheduleStore},
    storage::{
        atomic, ensure_dir_no_reparse, read as storage_read, regular_exists_no_follow,
        remove_if_present, verify_dir_no_reparse,
    },
};
use chrono::{DateTime, SecondsFormat, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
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
/// Persisted check metadata file inside `<state_dir>` (strict v1 schema for rollback safety).
pub const UPDATER_STATE_FILE_NAME: &str = "updater-state.json";
/// Persisted per-channel release notice cache inside `<state_dir>`, stored
/// separately from [`UPDATER_STATE_FILE_NAME`] so base v1 builds with
/// `deny_unknown_fields` remain rollback-compatible.
pub const UPDATER_CHANNEL_NOTICES_FILE_NAME: &str = "updater-channel-notices.json";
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
/// Upper bound on persisted `<state_dir>/updater-channel-notices.json` file size (16 KiB).
pub const MAX_UPDATER_CHANNEL_NOTICES_FILE_BYTES: usize = 16 * 1024;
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

/// Cached release notice isolated by feed URL and explicit release channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CachedChannelNotice {
    latest_version: Option<String>,
    last_checked_at: Option<String>,
    release_url: Option<String>,
}

/// Persisted per-channel release notice cache stored at `<state_dir>/updater-channel-notices.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedChannelNotices {
    schema_version: u8,
    #[serde(default)]
    notices: BTreeMap<String, CachedChannelNotice>,
}

impl Default for PersistedChannelNotices {
    fn default() -> Self {
        Self {
            schema_version: UPDATER_STATE_SCHEMA_VERSION,
            notices: BTreeMap::new(),
        }
    }
}

/// Persisted release-check metadata stored at `<state_dir>/updater-state.json`.
///
/// Kept strictly compatible with schema v1 (`deny_unknown_fields`) so older
/// binaries can roll back without failing to deserialize this file.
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
    let repo_slice =
        &url[GITHUB_API_REPOS_PREFIX.len()..url.len() - GITHUB_RELEASES_LATEST_SUFFIX.len()];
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

/// Parse and validate a GitHub `/releases/latest` JSON body under [`ReleaseChannel::Stable`].
pub fn parse_github_release(body: &[u8]) -> Result<ParsedGitHubRelease, RepoUpdaterError> {
    parse_github_release_for_channel(body, ReleaseChannel::Stable)
}

/// Parse and validate a GitHub `/releases/latest` JSON body under an explicit [`ReleaseChannel`].
///
/// Rejects malformed boolean flags (`draft`, `prerelease`), drafts on every channel,
/// and prereleases, invalid SemVer versions, or development tags on [`ReleaseChannel::Stable`].
pub fn parse_github_release_for_channel(
    body: &[u8],
    channel: ReleaseChannel,
) -> Result<ParsedGitHubRelease, RepoUpdaterError> {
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
    let draft = match obj.get("draft") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err(RepoUpdaterError::InvalidReleasePayload(
                "malformed draft flag".into(),
            ));
        }
    };
    let prerelease = match obj.get("prerelease") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err(RepoUpdaterError::InvalidReleasePayload(
                "malformed prerelease flag".into(),
            ));
        }
    };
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
    let version = release_channel::eligible_github_release(channel, &tag_name, draft, prerelease)
        .map_err(|reason| RepoUpdaterError::InvalidReleasePayload(reason.into()))?
        .to_string();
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

#[cfg(test)]
mod transport_tests;

/// Compare `current_version` and `latest_version` using semver precedence.
/// Returns `None` when either version is not valid semver.
#[must_use]
pub fn compute_update_available(current_version: &str, latest_version: &str) -> Option<bool> {
    let cur = Version::parse(release_channel::strip_version_prefix(current_version)).ok()?;
    let latest = Version::parse(release_channel::strip_version_prefix(latest_version)).ok()?;
    Some(latest.cmp_precedence(&cur).is_gt())
}

#[cfg(test)]
mod tests;

include!("repo_updater/transport.rs");

include!("repo_updater/store.rs");

include!("repo_updater/routes.rs");
