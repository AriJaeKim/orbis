//! Hourly account watch over sanctioned public feeds.
//!
//! `~/.fleet-watch/x-watch-config.json` is the single store. Sources are limited to a GitHub
//! Atom feed, the GitHub starred API, an RSS/Atom URL the operator provides, and the official
//! X API v2 (bearer token from the environment only, never persisted). X pages are never
//! scraped: without a feed or API access the X status is `awaiting_sanctioned_feed`.
//! New items go to the target thread's wake inbox once; seen IDs persist atomically.
#![forbid(unsafe_code)]

mod drain;
mod feed;
mod fetch;
mod outbox;
mod triage;
#[cfg(test)]
pub(crate) use drain::DrainOutcome;
pub(crate) use drain::{AccountWatchDrainer, DrainContext, DrainDelegation};
use outbox::{Delivery, PendingWakes, SavedWakes};
#[cfg(test)]
mod tests;

use crate::{
    storage::{atomic, ensure_dir_no_reparse, lock, read, regular_exists_no_follow},
    wake_inbox::WakeInbox,
};
use chrono::{DateTime, Utc};
use feed::{FeedItem, parse_feed, parse_github_starred, parse_x_timeline, status_id};
pub(crate) use feed::{valid_media, valid_summary};
use fetch::validate_url;
pub(crate) use fetch::{CurlFetch, Fetch};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const PATH: &str = "/v1/x-watch";
pub(crate) const MAX_BODY_BYTES: usize = 8 * 1024;
/// How often the daemon loop checks whether any account is due.
pub(crate) const TICK_CHECK_INTERVAL: Duration = Duration::from_secs(60);
pub(crate) const DEFAULT_TARGET_THREAD: &str = "link-investigation-triage";
const CONFIG_FILE: &str = "x-watch-config.json";
/// Alerts that were saved but can never be sent. Nothing reads it; it is kept for the operator.
const QUARANTINE_FILE: &str = "x-watch-quarantine.json";
const MAX_QUARANTINED_BATCHES: usize = 20;
const CONFIG_TOO_LARGE: &str = "x_watch_config_too_large";
const LOCK_FILE: &str = "x-watch-config.json.lock";
// Up to 20 accounts with 1,000 feed keys and 1,000 status IDs each, plus
// one pending poll of up to 6,000 clipped items. Check the actual encoding too.
const MAX_CONFIG_BYTES: usize = 32 * 1024 * 1024;
const MIN_INTERVAL_SECS: u64 = 900;
const MAX_INTERVAL_SECS: u64 = 86_400;
const DEFAULT_INTERVAL_SECS: u64 = 3_600;
/// Per list; the oldest IDs drop first.
const MAX_SEEN_IDS: usize = 1_000;
const MAX_ACCOUNTS: usize = 20;
const MAX_HANDLE_BYTES: usize = 15;
const MAX_ENV_NAME_BYTES: usize = 64;
const ALLOW: &str = "GET, HEAD, PATCH";
const ACCEPT_FEED: &str = "application/atom+xml, application/rss+xml, application/xml;q=0.9";
const ACCEPT_JSON: &str = "application/json";

const KIND_X: &str = "x_post";
const KIND_GITHUB_ATOM: &str = "github_atom";
const KIND_GITHUB_STARRED: &str = "github_starred";

pub(crate) const STATUS_ACTIVE: &str = "active";
pub(crate) const STATUS_AWAITING: &str = "awaiting_sanctioned_feed";

fn default_schema() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Config {
    #[serde(default = "default_schema")]
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interval_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    orbis_thread_id: Option<String>,
    /// Replaces the default triage instructions in wake prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    triage_instructions: Option<String>,
    /// A `.md` or `.txt` file below the Fleet Watch directory, used without inline text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    triage_instructions_path: Option<String>,
    #[serde(default)]
    accounts: Vec<Account>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_wakes: Option<SavedWakes>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Account {
    handle: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interval_seconds: Option<u64>,
    #[serde(default)]
    source_options: Sources,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen_status_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen_feed_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_checked_at: Option<String>,
    /// Per source kind: `{url, ok, error, checked_at, new_count, baselined}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_result: Option<Map<String, Value>>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Sources {
    #[serde(default)]
    rss_atom_url: Option<String>,
    #[serde(default)]
    x_api_v2_enabled: bool,
    #[serde(default)]
    x_api_v2_user_id: Option<String>,
    /// `env:NAME` only. The token itself is never stored.
    #[serde(default)]
    x_api_v2_secret_ref: Option<String>,
    #[serde(default)]
    github_atom_url: Option<String>,
    #[serde(default)]
    github_starred_url: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// Distinguishes an absent field (keep) from `null` (clear).
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Patch {
    handle: Option<String>,
    #[serde(default, deserialize_with = "present")]
    rss_atom_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    github_atom_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    github_starred_url: Option<Option<String>>,
    interval_seconds: Option<u64>,
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    triage_instructions: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    triage_instructions_path: Option<Option<String>>,
}

impl Patch {
    /// The triage instructions apply to every account, so changing them needs no handle.
    fn is_triage_only(&self) -> bool {
        (self.triage_instructions.is_some() || self.triage_instructions_path.is_some())
            && self.handle.is_none()
            && self.rss_atom_url.is_none()
            && self.github_atom_url.is_none()
            && self.github_starred_url.is_none()
            && self.interval_seconds.is_none()
            && self.enabled.is_none()
    }
}

type EnvLookup = dyn Fn(&str) -> Option<String> + Send + Sync;

fn process_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty() && !v.chars().any(char::is_control))
}

fn valid_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= MAX_HANDLE_BYTES
        && handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The env var a secret ref names, if it is a supported `env:NAME` ref.
fn env_name(secret_ref: Option<&str>) -> Option<&str> {
    let name = secret_ref?.strip_prefix("env:")?;
    (!name.is_empty()
        && name.len() <= MAX_ENV_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
    .then_some(name)
}

enum XSource {
    Api { url: String, token: String },
    Feed(String),
    Unavailable(&'static str),
}

fn x_source(sources: &Sources, env: &EnvLookup) -> XSource {
    if sources.x_api_v2_enabled {
        let Some(user) = sources
            .x_api_v2_user_id
            .as_deref()
            .filter(|id| feed::is_status_id(id))
        else {
            return XSource::Unavailable("x_api_v2_missing_user_id");
        };
        let Some(name) = env_name(sources.x_api_v2_secret_ref.as_deref()) else {
            return XSource::Unavailable("x_api_v2_secret_unsupported");
        };
        let Some(token) = env(name) else {
            return XSource::Unavailable("x_api_v2_token_missing");
        };
        let url = format!("https://api.x.com/2/users/{user}/tweets?max_results=20");
        return XSource::Api { url, token };
    }
    match sources.rss_atom_url.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => XSource::Feed(url.to_owned()),
        None => XSource::Unavailable(STATUS_AWAITING),
    }
}

fn x_status(sources: &Sources, env: &EnvLookup) -> &'static str {
    match x_source(sources, env) {
        XSource::Api { .. } | XSource::Feed(_) => STATUS_ACTIVE,
        XSource::Unavailable(code) => code,
    }
}

fn interval_secs(config: &Config, account: &Account) -> u64 {
    account
        .interval_seconds
        .or(config.interval_seconds)
        .unwrap_or(DEFAULT_INTERVAL_SECS)
        .clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS)
}

fn parse_time(raw: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn next_check(config: &Config, account: &Account) -> Option<DateTime<Utc>> {
    let last = parse_time(account.last_checked_at.as_deref())?;
    let secs = i64::try_from(interval_secs(config, account)).ok()?;
    Some(last + chrono::Duration::seconds(secs))
}

fn is_due(config: &Config, account: &Account, now: DateTime<Utc>) -> bool {
    account.enabled && next_check(config, account).is_none_or(|at| at <= now)
}

fn target_thread(config: &Config) -> String {
    config
        .orbis_thread_id
        .as_deref()
        .filter(|id| crate::threads::validate_id(id).is_ok())
        .unwrap_or(DEFAULT_TARGET_THREAD)
        .to_owned()
}

fn config_path(fw_dir: &Path) -> PathBuf {
    fw_dir.join(CONFIG_FILE)
}

/// `Ok(None)` when no config exists yet.
fn load(fw_dir: &Path) -> Result<Option<Config>, &'static str> {
    let path = config_path(fw_dir);
    match regular_exists_no_follow(&path) {
        Ok(false) => return Ok(None),
        Ok(true) => {}
        Err(_) => return Err("x_watch_config_unsafe"),
    }
    let bytes = read(&path, MAX_CONFIG_BYTES).map_err(|_| "x_watch_unavailable")?;
    serde_json::from_slice(fw_core::json::strip_utf8_bom(&bytes))
        .map(Some)
        .map_err(|_| "x_watch_config_invalid")
}

fn save(fw_dir: &Path, config: &Config) -> Result<(), &'static str> {
    ensure_dir_no_reparse(fw_dir).map_err(|_| "x_watch_unavailable")?;
    let path = config_path(fw_dir);
    if regular_exists_no_follow(&path).is_err() {
        return Err("x_watch_config_unsafe");
    }
    let mut bytes = serde_json::to_vec(config).map_err(|_| "x_watch_unavailable")?;
    bytes.push(b'\n');
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(CONFIG_TOO_LARGE);
    }
    atomic(&path, &bytes, None).map_err(|_| "x_watch_unavailable")
}

fn save_quarantine(fw_dir: &Path, bytes: &[u8]) -> Result<(), ()> {
    atomic(&fw_dir.join(QUARANTINE_FILE), bytes, None).map_err(|_| ())
}

fn status_of(config: Option<&Config>, env: &EnvLookup) -> &'static str {
    let Some(config) = config else {
        return "unconfigured";
    };
    let mut enabled = config.accounts.iter().filter(|a| a.enabled).peekable();
    if enabled.peek().is_none() {
        return "disabled";
    }
    if enabled.any(|a| x_status(&a.source_options, env) == STATUS_ACTIVE) {
        STATUS_ACTIVE
    } else {
        STATUS_AWAITING
    }
}

fn account_view(config: &Config, account: &Account, env: &EnvLookup) -> Value {
    let s = &account.source_options;
    // Only presence is reported; the token value never leaves the process.
    let token_present = s
        .x_api_v2_enabled
        .then(|| env_name(s.x_api_v2_secret_ref.as_deref()).map(|n| env(n).is_some()))
        .flatten();
    json!({
        "handle": account.handle,
        "enabled": account.enabled,
        "interval_seconds": interval_secs(config, account),
        "x_status": x_status(s, env),
        "sources": {
            "rss_atom_url": s.rss_atom_url,
            "github_atom_url": s.github_atom_url,
            "github_starred_url": s.github_starred_url,
            "x_api_v2_enabled": s.x_api_v2_enabled,
            "x_api_v2_token_present": token_present,
        },
        "last_checked_at": account.last_checked_at,
        "next_check_at": next_check(config, account).map(|t| t.to_rfc3339()),
        "seen_status_count": account.seen_status_ids.as_ref().map(Vec::len),
        "seen_feed_count": account.seen_feed_ids.as_ref().map(Vec::len),
        "last_result": account.last_result,
    })
}

fn view(fw_dir: &Path, config: Option<&Config>, env: &EnvLookup) -> Value {
    let accounts: Vec<Value> = config
        .map(|c| c.accounts.iter().map(|a| account_view(c, a, env)).collect())
        .unwrap_or_default();
    json!({
        "schema_version": SCHEMA_VERSION,
        "path": PATH,
        "status": status_of(config, env),
        "target_thread_id": config.map_or_else(|| DEFAULT_TARGET_THREAD.to_owned(), target_thread),
        "interval_bounds_seconds": [MIN_INTERVAL_SECS, MAX_INTERVAL_SECS],
        "accounts": accounts,
        "triage": triage::Contract::resolve(fw_dir, config).view(config),
    })
}

fn clean_url(value: Option<String>) -> Result<Option<String>, &'static str> {
    match value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(raw) => validate_url(&raw).map(|url| Some(url.to_string())),
    }
}

/// Clear a source's baseline so a changed URL seeds silently instead of replaying history.
fn reset_source(account: &mut Account, kind: &str) {
    if let Some(results) = account.last_result.as_mut() {
        results.remove(kind);
    }
}

fn apply_patch(
    fw_dir: &Path,
    config: &mut Config,
    patch: Patch,
    now: DateTime<Utc>,
) -> Result<(), Response> {
    let triage_only = patch.is_triage_only();
    triage::patch(
        fw_dir,
        config,
        patch.triage_instructions,
        patch.triage_instructions_path,
    )
    .map_err(|code| error(400, code))?;
    if triage_only {
        config.updated_at = Some(now.to_rfc3339());
        return Ok(());
    }
    if let Some(secs) = patch.interval_seconds
        && !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&secs)
    {
        return Err(error(400, "invalid_interval_seconds"));
    }
    let url = |v: Option<Option<String>>| {
        v.map(clean_url)
            .transpose()
            .map_err(|code| error(400, code))
    };
    let rss = url(patch.rss_atom_url)?;
    let atom = url(patch.github_atom_url)?;
    let starred = url(patch.github_starred_url)?;
    let index = match patch.handle.as_deref().map(str::trim) {
        Some(handle) => {
            let handle = handle.trim_start_matches('@');
            if !valid_handle(handle) {
                return Err(error(400, "invalid_handle"));
            }
            match config
                .accounts
                .iter()
                .position(|a| a.handle.eq_ignore_ascii_case(handle))
            {
                Some(i) => i,
                None if config.accounts.len() >= MAX_ACCOUNTS => {
                    return Err(error(409, "x_watch_account_limit"));
                }
                None => {
                    config.accounts.push(Account {
                        handle: handle.to_owned(),
                        enabled: true,
                        interval_seconds: None,
                        source_options: Sources::default(),
                        seen_status_ids: None,
                        seen_feed_ids: None,
                        last_checked_at: None,
                        last_result: None,
                        extra: Map::new(),
                    });
                    config.accounts.len() - 1
                }
            }
        }
        None if config.accounts.len() == 1 => 0,
        None => return Err(error(400, "handle_required")),
    };
    let account = &mut config.accounts[index];
    let sources = &mut account.source_options;
    let mut reset = Vec::new();
    if let Some(v) = rss {
        if sources.rss_atom_url != v {
            reset.push(KIND_X);
        }
        sources.rss_atom_url = v;
    }
    if let Some(v) = atom {
        if sources.github_atom_url != v {
            reset.push(KIND_GITHUB_ATOM);
        }
        sources.github_atom_url = v;
    }
    if let Some(v) = starred {
        if sources.github_starred_url != v {
            reset.push(KIND_GITHUB_STARRED);
        }
        sources.github_starred_url = v;
    }
    for kind in reset {
        reset_source(account, kind);
    }
    if let Some(secs) = patch.interval_seconds {
        account.interval_seconds = Some(secs);
    }
    if let Some(enabled) = patch.enabled {
        account.enabled = enabled;
    }
    config.updated_at = Some(now.to_rfc3339());
    Ok(())
}

include!("x_watch/polling.rs");
