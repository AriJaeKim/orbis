//! Open and merged PR snapshot caching and bounded `gh` CLI runner.
use super::gate_queue::short_head;
#[cfg(windows)]
use super::helpers::CREATE_NO_WINDOW;
use super::helpers::{MIB_BYTES, has_parent_dir};
use crate::storage::{
    read as storage_read, regular_exists_no_follow, verify_dir_no_reparse, verify_parent_no_reparse,
};
use chrono::{DateTime, Utc};
use fw_core::{
    json::{Limits, parse_strict},
    secrets::redact_string,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::Read;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Maximum byte size read for `<daemon_dir>/open_prs_cache.json` or `gh pr list` stdout (1 MiB).
pub const MAX_PR_CACHE_BYTES: usize = MIB_BYTES;
/// Cache TTL for live PR snapshots so `/v1/live` stays <5ms on the hot path.
pub const PR_CACHE_TTL: Duration = Duration::from_secs(60);
/// Subprocess timeout for `gh pr list` background refresh.
const GH_PR_TIMEOUT: Duration = Duration::from_secs(8);

/// Single open PR entry projected into `open_prs.items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrItem {
    pub number: u64,
    pub title: String,
    #[serde(
        rename = "headRefName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub head_ref_name: Option<String>,
    #[serde(rename = "headRefOid", default)]
    pub head_ref_oid: String,
    #[serde(default)]
    pub head_short: Option<String>,
    #[serde(default)]
    pub mergeable: String,
    #[serde(rename = "isDraft", default)]
    pub is_draft: bool,
    #[serde(rename = "updatedAt", default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub url: String,
}

/// Open PR snapshot projected into `/v1/live` (`open_prs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrsSnapshot {
    pub ok: bool,
    pub items: Vec<OpenPrItem>,
    pub count: Option<usize>,
    pub fetched_at: Option<String>,
}

impl OpenPrsSnapshot {
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            ok: false,
            items: Vec::new(),
            count: None,
            fetched_at: None,
        }
    }
}

pub use crate::ports::merged::MergedPrItem;

pub(crate) fn cached_merged_prs(dir: &Path) -> Vec<MergedPrItem> {
    LocalPrSnapshotBackend::cache_only()
        .pr_snapshot(Some(dir), Utc::now(), false)
        .merged_prs
        .items
}

/// Merged PR snapshot projected into `/v1/live` (`merged_prs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPrsSnapshot {
    pub count: Option<usize>,
    pub items: Vec<MergedPrItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

impl MergedPrsSnapshot {
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            count: None,
            items: Vec::new(),
            status: Some("unavailable".to_owned()),
        }
    }
}

/// Combined open + merged PR snapshot returned by [`PrSnapshotBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSnapshots {
    pub open_prs: OpenPrsSnapshot,
    pub merged_prs: MergedPrsSnapshot,
}

impl PrSnapshots {
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            open_prs: OpenPrsSnapshot::unavailable(),
            merged_prs: MergedPrsSnapshot::unavailable(),
        }
    }
}

/// Injectable backend providing `open_prs` and `merged_prs` snapshots for `/v1/live`.
pub trait PrSnapshotBackend: Send + Sync {
    fn pr_snapshot(
        &self,
        daemon_dir: Option<&Path>,
        now: DateTime<Utc>,
        force_refresh: bool,
    ) -> PrSnapshots;
}

/// Injectable `gh` CLI output fetcher for [`LocalPrSnapshotBackend`].
pub trait PrCommandRunner: Send + Sync {
    fn fetch_open_prs_json(&self) -> Option<Vec<u8>>;
    fn fetch_merged_prs_json(&self) -> Option<Vec<u8>>;
}

/// Default bounded `gh pr list` subprocess runner with `CREATE_NO_WINDOW` on Windows.
#[derive(Debug, Default, Clone)]
pub struct GhCliPrRunner;

fn run_bounded_gh(args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = fw_core::child_env::command("gh", fw_core::child_env::Child::Github);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout)
            .take((MAX_PR_CACHE_BYTES + 1) as u64)
            .read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + GH_PR_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let buf = reader.join().ok()?;
    if !status.success() || buf.len() > MAX_PR_CACHE_BYTES {
        return None;
    }
    Some(buf)
}

const DEFAULT_GITHUB_REPO: &str = "AriJaeKim/orbis";

fn resolve_github_repo(get: impl Fn(&str) -> Option<String>) -> String {
    ["ORBIS_GITHUB_REPO", "FW_GITHUB_REPO"]
        .into_iter()
        .filter_map(get)
        .find(|repo| {
            let valid = |part: &str| {
                part.as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            };
            repo.split_once('/')
                .is_some_and(|(owner, name)| valid(owner) && valid(name))
        })
        .unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_owned())
}

fn github_repo() -> String {
    resolve_github_repo(|key| std::env::var(key).ok())
}

impl PrCommandRunner for GhCliPrRunner {
    fn fetch_open_prs_json(&self) -> Option<Vec<u8>> {
        run_bounded_gh(&[
            "pr",
            "list",
            "-R",
            &github_repo(),
            "--state",
            "open",
            // One extra row detects a truncated 64-item projection.
            "--limit",
            "65",
            "--json",
            "number,title,headRefName,headRefOid,mergeable,isDraft,updatedAt,url",
        ])
    }

    fn fetch_merged_prs_json(&self) -> Option<Vec<u8>> {
        run_bounded_gh(&[
            "pr",
            "list",
            "-R",
            &github_repo(),
            "--state",
            "merged",
            "--limit",
            "15",
            "--json",
            "number,title,mergedAt,headRefName,headRefOid,url",
        ])
    }
}

#[derive(Debug, Default)]
struct PrCacheState {
    cached_at: Option<Instant>,
    in_flight: bool,
    snapshot: Option<PrSnapshots>,
}

/// Default bounded, non-blocking cached PR snapshot reader.
///
/// Reads optional `<daemon_dir>/open_prs_cache.json` (and `merged_prs_cache.json`) fail-closed;
/// when absent and a [`PrCommandRunner`] is configured, refreshes asynchronously in a single
/// background thread with a 60s TTL cache so `/v1/live` stays <5ms on the hot path.
#[derive(Clone)]
pub struct LocalPrSnapshotBackend {
    runner: Option<Arc<dyn PrCommandRunner>>,
    ttl: Duration,
    state: Arc<Mutex<PrCacheState>>,
}

impl Default for LocalPrSnapshotBackend {
    fn default() -> Self {
        Self::with_gh()
    }
}

impl LocalPrSnapshotBackend {
    /// Construct a backend backed by [`GhCliPrRunner`] with the default 60s TTL.
    #[must_use]
    pub fn with_gh() -> Self {
        Self::with_runner_and_ttl(Some(Arc::new(GhCliPrRunner)), PR_CACHE_TTL)
    }

    /// Construct a cache-file-only backend that never spawns `gh` subprocesses.
    #[must_use]
    pub fn cache_only() -> Self {
        Self::with_runner_and_ttl(None, PR_CACHE_TTL)
    }

    /// Construct a backend with an explicit command runner and cache TTL (useful for tests).
    #[must_use]
    pub fn with_runner_and_ttl(runner: Option<Arc<dyn PrCommandRunner>>, ttl: Duration) -> Self {
        Self {
            runner,
            ttl,
            state: Arc::new(Mutex::new(PrCacheState::default())),
        }
    }
}

fn sanitize_pr_url(raw: Option<&str>, number: u64) -> String {
    let trimmed = raw.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        format!("https://github.com/{}/pull/{number}", github_repo())
    } else {
        redact_string(trimmed)
    }
}

fn parse_open_pr_item(obj: &Map<String, Value>) -> Option<OpenPrItem> {
    let number = obj
        .get("number")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string)?;
    let head_ref_oid = obj
        .get("headRefOid")
        .or_else(|| obj.get("head_ref_oid"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let head_short = obj
        .get("head_short")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| short_head(&head_ref_oid));
    let head_ref_name = obj
        .get("headRefName")
        .or_else(|| obj.get("head_ref_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let mergeable = obj
        .get("mergeable")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("UNKNOWN")
        .to_owned();
    let is_draft = obj
        .get("isDraft")
        .or_else(|| obj.get("is_draft"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let updated_at = obj
        .get("updatedAt")
        .or_else(|| obj.get("updated_at"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let url = sanitize_pr_url(obj.get("url").and_then(Value::as_str), number);
    Some(OpenPrItem {
        number,
        title,
        head_ref_name,
        head_ref_oid,
        head_short,
        mergeable,
        is_draft,
        updated_at,
        url,
    })
}

fn parse_open_prs_items_array(arr: &[Value]) -> Option<Vec<OpenPrItem>> {
    let mut out = Vec::with_capacity(arr.len().min(64));
    for entry in arr.iter().take(64) {
        let obj = entry.as_object()?;
        out.push(parse_open_pr_item(obj)?);
    }
    Some(out)
}

fn parse_merged_pr_item(obj: &Map<String, Value>) -> Option<MergedPrItem> {
    let number = obj
        .get("number")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string)?;
    let head_ref_oid = obj
        .get("headRefOid")
        .or_else(|| obj.get("head_ref_oid"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let head_short = obj
        .get("head_short")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| head_ref_oid.as_deref().and_then(short_head));
    let head_ref_name = obj
        .get("headRefName")
        .or_else(|| obj.get("head_ref_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let merged_at = obj
        .get("mergedAt")
        .or_else(|| obj.get("merged_at"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_string);
    let url = sanitize_pr_url(obj.get("url").and_then(Value::as_str), number);
    Some(MergedPrItem {
        number,
        title,
        merged_at,
        head_ref_name,
        head_ref_oid,
        head_short,
        url,
    })
}

fn parse_merged_prs_items_array(arr: &[Value]) -> Option<Vec<MergedPrItem>> {
    let mut out = Vec::with_capacity(arr.len().min(32));
    for entry in arr.iter().take(32) {
        let obj = entry.as_object()?;
        out.push(parse_merged_pr_item(obj)?);
    }
    Some(out)
}

fn parse_open_prs_json_bytes(bytes: &[u8], now: DateTime<Utc>) -> Option<OpenPrsSnapshot> {
    let val = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_PR_CACHE_BYTES,
            max_depth: 16,
        },
    )
    .ok()?;
    parse_open_prs_value(&val, Some(now))
}

include!("prs/snapshots.rs");
