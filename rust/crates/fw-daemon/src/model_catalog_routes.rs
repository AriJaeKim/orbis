//! Live-discovered provider model catalog routes for the loopback API.
//!
//! - `GET /v1/models/catalog`: returns T3-style live-discovered provider model
//!   catalogs (per-provider availability, discovered model IDs, labels,
//!   supported effort levels, tier, `source`, and `fetched_at`). Never returns
//!   fabricated static models when a provider is unavailable, and enforces the
//!   model denylist.
//! - `POST /v1/models/refresh`: triggers a bounded refresh probe for all
//!   providers (or `{ "provider": "<id>" }`) via an injectable probe trait and
//!   returns the updated catalog JSON.
//!
//! T3 owns provider readiness and its discovery snapshots; only model metadata
//! is projected from those local files.
#![forbid(unsafe_code)]

use crate::t3_quota::T3QuotaConfig;
use chrono::{DateTime, Utc};
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Route path for reading the discovered model catalog.
pub const MODEL_CATALOG_PATH: &str = "/v1/models/catalog";

/// Route path for triggering a bounded model catalog refresh probe.
pub const MODEL_REFRESH_PATH: &str = "/v1/models/refresh";

/// Maximum request body size accepted by `POST /v1/models/refresh` (1 KiB).
pub const MAX_MODEL_REFRESH_BODY_BYTES: usize = 1024;

/// Ordered list of T3-managed provider IDs projected by the model catalog API.
pub const PROVIDERS: &[&str] = &[
    "antigravity",
    "claudeAgent",
    "codex",
    fw_core::providers::CODEX_API,
    "cursor",
    "fx",
    "grok",
    "kiro",
    "muse",
    "opencode",
    "pi",
];

const MAX_CACHE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const REFRESH_PROBE_TIMEOUT_SECS: u64 = 2;
const REFRESH_PROBE_TIMEOUT: Duration = Duration::from_secs(REFRESH_PROBE_TIMEOUT_SECS);
const REFRESH_POLL_INTERVAL_MS: u64 = 20;
const REFRESH_POLL_INTERVAL: Duration = Duration::from_millis(REFRESH_POLL_INTERVAL_MS);
const DEFAULT_LLAMA_CPP_PORT: u16 = 8080;
const LOCAL_CATALOG_TIMEOUT_MS: u64 = 300;
const LOCAL_CATALOG_MAX_RESPONSE_BYTES: usize = MAX_CACHE_FILE_BYTES as usize;

/// A single allowed, live-discovered model projected into the catalog response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    #[serde(default)]
    pub sundowned: bool,
    #[serde(default)]
    pub superseded_by: Option<String>,
    pub id: String,
    pub label: String,
    pub supported_effort_levels: Vec<String>,
    pub tier: Option<String>,
    #[serde(skip)]
    pub capabilities: crate::model_registry::Capabilities,
    #[serde(skip)]
    pub option_keys: Vec<String>,
    #[serde(skip)]
    pub raw_observed_efforts: Option<Vec<String>>,
}

/// Discovery output returned by a [`ModelCatalogProbe`] for one provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDiscovery {
    pub models: Vec<DiscoveredModel>,
    pub fetched_at: DateTime<Utc>,
    pub live: bool,
}

/// Injectable probe interface for discovering or refreshing provider model catalogs.
pub trait ModelCatalogProbe {
    fn providers(&self) -> Vec<String> {
        PROVIDERS.iter().map(|id| (*id).to_owned()).collect()
    }

    /// Discover models for `provider`. When `refresh` is `true`, the probe may
    /// perform a bounded live refresh before reading the updated catalog.
    /// Returns `None` when the provider is unavailable.
    fn discover(&self, provider: &str, refresh: bool) -> Option<ProviderDiscovery>;
}

/// Default local probe backed by T3's provider cache directory and Codex's
/// on-disk discovery cache.
#[derive(Debug, Clone)]
pub struct LocalProbe {
    runtimes: std::collections::BTreeMap<String, String>,
    probe_runtimes: bool,
    t3_home: PathBuf,
    codex_home: PathBuf,
    t3_quota: T3QuotaConfig,
}

impl LocalProbe {
    /// Construct a probe pointing at explicit T3 and Codex home directories.
    #[must_use]
    pub fn new(t3_home: PathBuf, codex_home: PathBuf) -> Self {
        Self {
            t3_home,
            codex_home,
            runtimes: Default::default(),
            probe_runtimes: true,
            t3_quota: T3QuotaConfig::default(),
        }
    }

    /// Resolve T3 and Codex home directories from `T3CODE_HOME` / `CODEX_HOME`
    /// with fallback to the current user's home directory.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let home = std::env::home_dir()?;
        Some(Self {
            runtimes: runtime_urls(&Value::Null),
            probe_runtimes: true,
            t3_quota: T3QuotaConfig::default(),
            t3_home: std::env::var_os("T3CODE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".t3")),
            codex_home: std::env::var_os("CODEX_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex")),
        })
    }

    #[must_use]
    fn without_runtime_probes(&self) -> Self {
        let mut clone = self.clone();
        clone.probe_runtimes = false;
        clone
    }
}

pub(crate) fn read_json(path: &Path) -> Option<Value> {
    let file = crate::t3_provider::open_source(path).ok()?;
    let bytes = crate::storage::read_bounded(file, MAX_CACHE_FILE_BYTES as usize).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Returns `true` when `id` matches any entry in [`crate::dispatch_eval::FORBIDDEN_MODELS`].
#[must_use]
pub fn is_denied_model(id: &str) -> bool {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    let base = tail.split(':').next().unwrap_or(tail);
    crate::dispatch_eval::FORBIDDEN_MODELS
        .iter()
        .any(|blocked| {
            let blocked_lower = blocked.to_ascii_lowercase();
            base == blocked_lower || tail.contains(&blocked_lower)
        })
}

fn build_model(
    item: &Value,
    id: &str,
    label: &str,
    efforts: impl IntoIterator<Item = String>,
    tier: Option<&str>,
) -> Option<DiscoveredModel> {
    let id = id.trim();
    if is_denied_model(id) {
        return None;
    }
    let label = label.trim();
    let label = if label.is_empty() { id } else { label };
    let mut supported_effort_levels = Vec::new();
    for level in efforts {
        let trimmed = level.trim();
        if !trimmed.is_empty() && !supported_effort_levels.iter().any(|e| e == trimmed) {
            supported_effort_levels.push(trimmed.to_owned());
        }
    }
    let advertised = item.pointer("/capabilities/optionDescriptors").is_some();
    let raw_observed_efforts = Some(supported_effort_levels.clone());
    let label = if fw_core::direct_cli_runner::is_helium(id) {
        if advertised || !supported_effort_levels.is_empty() {
            supported_effort_levels.retain(|v| fw_core::direct_cli_runner::HELIUM_EFFORTS.contains(&v.as_str()));
        } else {
            supported_effort_levels = fw_core::direct_cli_runner::HELIUM_EFFORTS
                .map(str::to_owned)
                .to_vec();
        }
        "Gemini Helium"
    } else if fw_core::direct_cli_runner::is_carbon(id) {
        if advertised || !supported_effort_levels.is_empty() {
            supported_effort_levels.retain(|v| fw_core::direct_cli_runner::CARBON_EFFORTS.contains(&v.as_str()));
        } else {
            supported_effort_levels = fw_core::direct_cli_runner::CARBON_EFFORTS
                .map(str::to_owned)
                .to_vec();
        }
        "Gemini 4 Carbon"
    } else {
        label
    };
    let tier = tier
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let mut option_keys = Vec::new();
    if let Some(descriptors) = item
        .pointer("/capabilities/optionDescriptors")
        .and_then(Value::as_array)
    {
        for desc in descriptors {
            if let Some(opt_id) = desc["id"].as_str().map(str::trim)
                && !opt_id.is_empty()
                && !option_keys.iter().any(|existing| existing == opt_id)
            {
                option_keys.push(opt_id.to_owned());
            }
        }
    }
    if item
        .get("supported_reasoning_levels")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty())
        && !option_keys.iter().any(|k| k == "reasoningEffort")
    {
        option_keys.push("reasoningEffort".to_owned());
    }
    Some(DiscoveredModel {
        sundowned: false,
        superseded_by: None,
        id: id.to_owned(),
        label: label.to_owned(),
        supported_effort_levels,
        tier,
        capabilities: crate::provider_ingest::catalog_capabilities(item),
        option_keys,
        raw_observed_efforts,
    })
}

pub(crate) fn ready(record: &Value) -> bool {
    fw_core::t3_instances::t3_cache_ready(record)
}

mod model_sundown;
pub(crate) use model_sundown::{reconcile, successors};
fn project_t3(record: &Value) -> Option<ProviderDiscovery> {
    if !ready(record) {
        return None;
    }
    let fetched_at = record["checkedAt"].as_str()?.parse().ok()?;
    let mut models: Vec<_> = record["models"]
        .as_array()?
        .iter()
        .filter_map(|m| {
            let id = m["slug"].as_str()?;
            let efforts = m
                .pointer("/capabilities/optionDescriptors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|o| {
                    let key = o["id"].as_str();
                    if id.starts_with("gemini-") { key == Some("thought_level") }
                    else if id.starts_with("claude-") { key == Some("effort") }
                    else if id.starts_with("gpt-") { key == Some("reasoningEffort") }
                    else { matches!(key, Some("effort" | "reasoningEffort" | "thought_level")) }
                })
                .filter_map(|o| o["options"].as_array())
                .flatten()
                .filter_map(|o| o["id"].as_str())
                .map(str::to_owned);
            build_model(
                m,
                id,
                m["name"].as_str().unwrap_or(id),
                efforts,
                m["tier"].as_str(),
            )
        })
        .collect();
    reconcile(&mut models);
    Some(ProviderDiscovery {
        models,
        fetched_at,
        live: false,
    })
}

// The CLI can fall back to bundled models. Accept only its on-disk
// authenticated discovery receipt and only mark an advanced timestamp as live.
fn refresh_codex(quota: &T3QuotaConfig, fallback: &Path) -> Option<ProviderDiscovery> {
    use fw_core::child_env::{self, Child};
    const ARGS: [&str; 2] = ["debug", "models"];
    #[cfg(windows)]
    let mut cmd = {
        use crate::web_host_routes::{ResolvedCliTarget, resolve_cli_target};

        match resolve_cli_target("codex", std::env::var_os("PATH").as_deref()) {
            Some(ResolvedCliTarget::Direct(exe)) => {
                let mut command = child_env::command(exe, Child::Codex);
                command.args(ARGS);
                command
            }
            Some(ResolvedCliTarget::NodeScript { node_exe, script }) => {
                let mut command = child_env::command(node_exe, Child::Codex);
                command.arg(script).args(ARGS);
                command
            }
            Some(ResolvedCliTarget::CmdShim(shim)) => {
                let Ok(command) = crate::windows_spawn::batch_command(&shim, &ARGS, Child::Codex)
                else {
                    return None;
                };
                command
            }
            None => return None,
        }
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut command = child_env::command("codex", Child::Codex);
        command.args(ARGS);
        command
    };
    let private = crate::t3_provider::configure(&mut cmd, "codex", Some(quota)).ok()?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    if !refresh_succeeded(&mut cmd, REFRESH_PROBE_TIMEOUT) {
        return None;
    }
    let path = private
        .as_ref()
        .map(|home| home.path().join("models_cache.json"));
    codex_catalog(path.as_deref().unwrap_or(fallback))
}

fn refresh_succeeded(cmd: &mut Command, timeout: Duration) -> bool {
    let Ok(mut guard) = fw_meters::ChildGuard::spawn_in_tree(cmd) else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    let success = loop {
        if Instant::now() >= deadline {
            break false;
        }
        match guard.try_wait_exited() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => std::thread::sleep(REFRESH_POLL_INTERVAL),
            Err(_) => break false,
        }
    };
    guard.kill_and_wait();
    success
}

fn codex_catalog(path: &Path) -> Option<ProviderDiscovery> {
    let data = read_json(path)?;
    let fetched_at = data["fetched_at"].as_str()?.parse().ok()?;
    let mut models: Vec<_> = data["models"]
        .as_array()?
        .iter()
        .filter(|m| m["visibility"] == "list")
        .filter_map(|m| {
            let id = m["slug"].as_str()?;
            let levels = m["supported_reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| e["effort"].as_str())
                .map(str::to_owned);
            build_model(
                m,
                id,
                m["display_name"].as_str().unwrap_or(id),
                levels,
                m["tier"].as_str(),
            )
        })
        .collect();
    reconcile(&mut models);
    Some(ProviderDiscovery {
        models,
        fetched_at,
        live: false,
    })
}

fn runtime_urls(registry: &Value) -> std::collections::BTreeMap<String, String> {
    use crate::live_routes::{DEFAULT_BONSAI_PORT, DEFAULT_LOCAL_LLM_PORT, DEFAULT_OLLAMA_PORT};
    let mut urls = std::collections::BTreeMap::new();
    for (id, port, path) in [
        ("ollama", DEFAULT_OLLAMA_PORT, "/api/tags"),
        ("bonsai", DEFAULT_BONSAI_PORT, "/v1/models"),
        ("qwen4", DEFAULT_LOCAL_LLM_PORT, "/v1/models"),
        ("llama.cpp", DEFAULT_LLAMA_CPP_PORT, "/v1/models"),
    ] {
        urls.insert(id.to_owned(), format!("http://127.0.0.1:{port}{path}"));
    }
    // The validated registry overrides conventional ports. The transport independently
    // enforces loopback-only HTTP, including for configured OpenAI-compatible runtimes.
    for (id, row) in registry.as_object().into_iter().flatten() {
        urls.remove(id);
        if row["enabled"] != true || row["auth_mode"] != "local" {
            continue;
        }
        let Some(base) = row["base_url"].as_str() else {
            continue;
        };
        let base = base.trim_end_matches('/');
        let url = if id == "ollama" || row["protocol"] == "ollama" {
            format!(
                "{}/api/tags",
                base.trim_end_matches("/v1").trim_end_matches("/api")
            )
        } else if base.ends_with("/v1") {
            format!("{base}/models")
        } else {
            format!("{base}/v1/models")
        };
        urls.insert(id.clone(), url);
    }
    urls
}

fn runtime_models(data: &Value) -> Vec<DiscoveredModel> {
    data["data"]
        .as_array()
        .or_else(|| data["models"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["id"].as_str().or_else(|| m["name"].as_str())?;
            build_model(m, id, id, [], None)
        })
        .collect()
}

fn local_catalog(url: &str) -> Option<ProviderDiscovery> {
    use crate::provider_ingest::{
        HttpMethod, LoopbackIngestTransport, ProviderIngestTransport, TransportRequest,
    };
    let response = LoopbackIngestTransport
        .execute(&TransportRequest {
            method: HttpMethod::Get,
            url: url.to_owned(),
            headers: vec![],
            body: vec![],
            timeout: Duration::from_millis(LOCAL_CATALOG_TIMEOUT_MS),
            max_response_bytes: LOCAL_CATALOG_MAX_RESPONSE_BYTES,
        })
        .ok()?;
    if response.status != 200 {
        return None;
    }
    let models = runtime_models(&serde_json::from_slice(&response.body).ok()?);
    (!models.is_empty()).then(|| ProviderDiscovery {
        models,
        fetched_at: Utc::now(),
        live: true,
    })
}

#[cfg(test)]
mod tests;

include!("model_catalog_routes/cache.rs");
include!("model_catalog_routes/discovery.rs");
