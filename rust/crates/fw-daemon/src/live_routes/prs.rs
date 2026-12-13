//! Open and merged PR snapshot caching and bounded `gh` CLI runner.
use super::gate_queue::short_head;
use super::helpers::{MIB_BYTES, has_parent_dir};
#[cfg(windows)]
use super::helpers::CREATE_NO_WINDOW;
use crate::storage::{
    read as storage_read, regular_exists_no_follow, verify_dir_no_reparse,
    verify_parent_no_reparse,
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
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Maximum byte size read for `<daemon_dir>/open_prs_cache.json` or `gh pr list` stdout (1 MiB).
pub const MAX_PR_CACHE_BYTES: usize = MIB_BYTES;
/// Cache TTL for live PR snapshots so `/v1/live` & `/api/live` stay <5ms on the hot path.
pub const PR_CACHE_TTL: Duration = Duration::from_secs(60);
/// Subprocess timeout for `gh pr list` background refresh.
const GH_PR_TIMEOUT: Duration = Duration::from_secs(8);

/// Single open PR entry projected into `open_prs.items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrItem {
    pub number: u64,
    pub title: String,
    #[serde(rename = "headRefName", default, skip_serializing_if = "Option::is_none")]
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

/// Open PR snapshot projected into `/v1/live` and `/api/live` (`open_prs`).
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

/// Single recently merged PR entry projected into `merged_prs.items`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPrItem {
    pub number: u64,
    pub title: String,
    #[serde(rename = "mergedAt", default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<String>,
    #[serde(rename = "headRefName", default, skip_serializing_if = "Option::is_none")]
    pub head_ref_name: Option<String>,
    #[serde(rename = "headRefOid", default, skip_serializing_if = "Option::is_none")]
    pub head_ref_oid: Option<String>,
    #[serde(default)]
    pub head_short: Option<String>,
    #[serde(default)]
    pub url: String,
}

/// Merged PR snapshot projected into `/v1/live` and `/api/live` (`merged_prs`).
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

/// Injectable backend providing `open_prs` and `merged_prs` snapshots for `/v1/live` & `/api/live`.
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
    let mut cmd = Command::new("gh");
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
                part.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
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
/// background thread with a 60s TTL cache so `/v1/live` and `/api/live` stay <5ms on the hot path.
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
    pub fn with_runner_and_ttl(
        runner: Option<Arc<dyn PrCommandRunner>>,
        ttl: Duration,
    ) -> Self {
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
    let number = obj.get("number").and_then(Value::as_u64).filter(|n| *n > 0)?;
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
    let number = obj.get("number").and_then(Value::as_u64).filter(|n| *n > 0)?;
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

fn parse_open_prs_value(val: &Value, fetched: Option<DateTime<Utc>>) -> Option<OpenPrsSnapshot> {
    match val {
        Value::Array(arr) => {
            let items = parse_open_prs_items_array(arr)?;
            let count = items.len();
            if count != arr.len() { return None; }
            Some(OpenPrsSnapshot {
                ok: true,
                items,
                count: Some(count),
                fetched_at: fetched.map(|ts| ts.to_rfc3339()),
            })
        }
        Value::Object(map) => {
            if map.get("ok").is_some_and(|v| v != true)
                || map.get("truncated").is_some_and(|v| v != false)
            {
                return Some(OpenPrsSnapshot::unavailable());
            }
            if let Some(inner) = map.get("open_prs") {
                return parse_open_prs_value(inner, fetched);
            }
            let arr = map.get("items").and_then(Value::as_array)?;
            let items = parse_open_prs_items_array(arr)?;
            let count = items.len();
            if count != arr.len() || map.get("count").is_some_and(|v| v.as_u64() != Some(count as u64)) {
                return None;
            }
            let fetched_at = map
                .get("fetched_at")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(redact_string);
            Some(OpenPrsSnapshot {
                ok: true,
                items,
                count: Some(count),
                fetched_at,
            })
        }
        _ => None,
    }
}

fn parse_merged_prs_json_bytes(bytes: &[u8]) -> Option<MergedPrsSnapshot> {
    let val = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_PR_CACHE_BYTES,
            max_depth: 16,
        },
    )
    .ok()?;
    parse_merged_prs_value(&val)
}

fn parse_merged_prs_value(val: &Value) -> Option<MergedPrsSnapshot> {
    match val {
        Value::Array(arr) => {
            let items = parse_merged_prs_items_array(arr)?;
            let count = items.len();
            Some(MergedPrsSnapshot {
                count: Some(count),
                items,
                status: None,
            })
        }
        Value::Object(map) => {
            if map.get("status").and_then(Value::as_str) == Some("unavailable") {
                return Some(MergedPrsSnapshot::unavailable());
            }
            let arr = map.get("items").and_then(Value::as_array)?;
            let items = parse_merged_prs_items_array(arr)?;
            let count = items.len();
            Some(MergedPrsSnapshot {
                count: Some(count),
                items,
                status: None,
            })
        }
        _ => None,
    }
}

pub(super) enum CachePresence {
    Missing,
    Present(PathBuf),
    Invalid,
}

pub(super) fn inspect_daemon_cache_file(daemon_dir: &Path, file_name: &str) -> CachePresence {
    if daemon_dir.as_os_str().is_empty()
        || has_parent_dir(daemon_dir)
        || verify_dir_no_reparse(daemon_dir).is_err()
    {
        return CachePresence::Invalid;
    }
    let path = daemon_dir.join(file_name);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            if verify_parent_no_reparse(&path).is_ok()
                && regular_exists_no_follow(&path).unwrap_or(false)
            {
                CachePresence::Present(path)
            } else {
                CachePresence::Invalid
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => CachePresence::Missing,
        Err(_) => CachePresence::Invalid,
    }
}

pub(super) fn read_pr_snapshots_from_cache_files(
    daemon_dir: &Path,
    _now: DateTime<Utc>,
) -> Option<PrSnapshots> {
    match inspect_daemon_cache_file(daemon_dir, "open_prs_cache.json") {
        CachePresence::Missing => None,
        CachePresence::Invalid => Some(PrSnapshots::unavailable()),
        CachePresence::Present(open_path) => {
            let Ok(bytes) = storage_read(&open_path, MAX_PR_CACHE_BYTES) else {
                return Some(PrSnapshots::unavailable());
            };
            let Ok(val) = parse_strict(
                &bytes,
                Limits {
                    max_bytes: MAX_PR_CACHE_BYTES,
                    max_depth: 16,
                },
            ) else {
                return Some(PrSnapshots::unavailable());
            };
            let Some(open_prs) = parse_open_prs_value(&val, None) else {
                return Some(PrSnapshots::unavailable());
            };
            let embedded_merged = val
                .as_object()
                .and_then(|m| m.get("merged_prs"))
                .and_then(parse_merged_prs_value);
            let merged_prs = if let Some(merged) = embedded_merged {
                merged
            } else {
                match inspect_daemon_cache_file(daemon_dir, "merged_prs_cache.json") {
                    CachePresence::Present(merged_path) => storage_read(&merged_path, MAX_PR_CACHE_BYTES)
                        .ok()
                        .and_then(|b| parse_merged_prs_json_bytes(&b))
                        .unwrap_or_else(MergedPrsSnapshot::unavailable),
                    CachePresence::Missing | CachePresence::Invalid => {
                        MergedPrsSnapshot::unavailable()
                    }
                }
            };
            Some(PrSnapshots {
                open_prs,
                merged_prs,
            })
        }
    }
}

impl PrSnapshotBackend for LocalPrSnapshotBackend {
    fn pr_snapshot(
        &self,
        daemon_dir: Option<&Path>,
        now: DateTime<Utc>,
        force_refresh: bool,
    ) -> PrSnapshots {
        if let Some(dir) = daemon_dir
            && let Some(cached) = read_pr_snapshots_from_cache_files(dir, now)
        {
            return cached;
        }

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fresh = guard
            .cached_at
            .is_some_and(|ts| ts.elapsed() < self.ttl);
        if (!fresh || force_refresh)
            && !guard.in_flight
            && let Some(runner) = self.runner.as_ref().map(Arc::clone)
        {
            guard.in_flight = true;
            guard.cached_at = Some(Instant::now());
            let state = Arc::clone(&self.state);
            let spawn_res = thread::Builder::new()
                .name("fw-pr-snapshot".into())
                .spawn(move || {
                    let fetched_at = Utc::now();
                    let open_prs = runner
                        .fetch_open_prs_json()
                        .and_then(|b| parse_open_prs_json_bytes(&b, fetched_at))
                        .unwrap_or_else(OpenPrsSnapshot::unavailable);
                    let merged_prs = runner
                        .fetch_merged_prs_json()
                        .and_then(|b| parse_merged_prs_json_bytes(&b))
                        .unwrap_or_else(MergedPrsSnapshot::unavailable);
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.snapshot = Some(PrSnapshots { open_prs, merged_prs });
                    guard.cached_at = Some(Instant::now());
                    guard.in_flight = false;
                });
            if spawn_res.is_err() {
                guard.snapshot = None;
                guard.in_flight = false;
            }
        }
        guard
            .snapshot
            .clone()
            .unwrap_or_else(PrSnapshots::unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_repo_uses_first_valid_override_or_orbis() {
        assert_eq!(resolve_github_repo(|_| None), "AriJaeKim/orbis");
        let resolve = |primary: &str| {
            resolve_github_repo(|key| match key {
                "ORBIS_GITHUB_REPO" => Some(primary.to_owned()),
                "FW_GITHUB_REPO" => Some("legacy/repo".to_owned()),
                _ => None,
            })
        };
        assert_eq!(resolve("org_1/project.v2-rc"), "org_1/project.v2-rc");
        assert_eq!(resolve("9Org/2project_v1"), "9Org/2project_v1");
        for bad in [
            "--help/repo", "../repo", "owner/..", "./repo", "owner/-flag", "_org/repo", "a/.git",
            "", "owner", "/repo", "org/", "a/b/c", "a/b c", "a/b?", "a/\u{e9}", "a/b\n",
        ] {
            assert_eq!(resolve(bad), "legacy/repo");
            assert_eq!(
                resolve_github_repo(|_| Some(bad.to_owned())),
                DEFAULT_GITHUB_REPO
            );
        }
    }

    #[test]
    fn open_pr_branch_survives_live_projection_and_deserialization() {
        let data = br#"[{"number":7,"title":"Fix","headRefName":"fix/drawer"}]"#;
        let snapshot = parse_open_prs_json_bytes(data, Utc::now()).unwrap();
        let item = serde_json::to_value(&snapshot.items[0]).unwrap();
        assert_eq!(item["headRefName"], "fix/drawer");
        let parsed: OpenPrItem = serde_json::from_value(item).unwrap();
        assert_eq!(parsed.head_ref_name.as_deref(), Some("fix/drawer"));
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn pr_snapshot_rejects_truncation_and_does_not_redate_disk_data() {
        let row = serde_json::json!({"number": 1, "title": "test"});
        let oversized = Value::Array(vec![row; 65]);
        assert!(parse_open_prs_value(&oversized, Some(Utc::now())).is_none());
        for value in [
            serde_json::json!({"items": [], "count": 1}),
            serde_json::json!({"items": [], "truncated": true}),
            serde_json::json!({"ok": false, "open_prs": []}),
        ] {
            assert!(!parse_open_prs_value(&value, Some(Utc::now())).is_some_and(|s| s.ok));
        }
        let disk = parse_open_prs_value(&serde_json::json!([]), None).unwrap();
        assert!(disk.fetched_at.is_none());
    }

    #[test]
    fn pr_snapshot_failed_refresh_invalidates_previous_success() {
        struct Failing;
        impl PrCommandRunner for Failing {
            fn fetch_open_prs_json(&self) -> Option<Vec<u8>> { None }
            fn fetch_merged_prs_json(&self) -> Option<Vec<u8>> { None }
        }
        let backend = LocalPrSnapshotBackend::with_runner_and_ttl(Some(Arc::new(Failing)), PR_CACHE_TTL);
        let now = Utc::now();
        let mut previous = PrSnapshots::unavailable();
        previous.open_prs = parse_open_prs_json_bytes(b"[]", now).unwrap();
        assert!(previous.open_prs.ok);
        backend.state.lock().unwrap().snapshot = Some(previous);
        backend.pr_snapshot(None, now, true);
        let deadline = Instant::now() + Duration::from_secs(2);
        while backend.state.lock().unwrap().in_flight {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let refreshed = backend.pr_snapshot(None, now, false);
        assert!(!refreshed.open_prs.ok);
        assert_eq!(refreshed.open_prs.count, None);
    }
}
