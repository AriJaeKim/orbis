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

use crate::http::{Response, SCHEMA_VERSION, error, json_response};
use crate::t3_quota::T3QuotaConfig;
use chrono::{DateTime, Utc};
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
const REFRESH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const REFRESH_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// A single allowed, live-discovered model projected into the catalog response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    pub label: String,
    pub supported_effort_levels: Vec<String>,
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning_effort: Option<bool>,
    #[serde(skip)]
    pub capabilities: crate::model_registry::Capabilities,
    #[serde(skip)]
    pub(crate) inferred_effort_defaults: bool,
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
            t3_quota: T3QuotaConfig::default(),
            t3_home: std::env::var_os("T3CODE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".t3")),
            codex_home: std::env::var_os("CODEX_HOME")
                .filter(|v| !v.is_empty()).map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex")),
        })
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
    provider: &str,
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
    let mut capabilities = crate::provider_ingest::catalog_capabilities(item);
    let mut supported_effort_levels = Vec::new();
    let valid_effort = |s: &str| {
        !s.is_empty()
            && !s
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    };
    if capabilities.supports_reasoning_effort == Some(false) {
        capabilities.supported_effort_levels = None;
    } else {
        for level in efforts {
            let trimmed = level.trim();
            if valid_effort(trimmed) && !supported_effort_levels.iter().any(|e| e == trimmed) {
                supported_effort_levels.push(trimmed.to_owned());
            }
        }
        if supported_effort_levels.is_empty()
            && let Some(ref hinted) = capabilities.supported_effort_levels
        {
            for level in hinted {
                let trimmed = level.trim();
                if valid_effort(trimmed) && !supported_effort_levels.iter().any(|e| e == trimmed) {
                    supported_effort_levels.push(trimmed.to_owned());
                }
            }
        }
    }
    let mut inferred_effort_defaults = false;
    let label = if id == "gemini-helium" {
        if capabilities.supports_reasoning_effort != Some(false) {
            if supported_effort_levels.is_empty()
                && capabilities.supports_reasoning_effort.is_none()
            {
                inferred_effort_defaults = true;
            }
            supported_effort_levels = ["low", "medium", "high", "xhigh"].map(str::to_owned).to_vec();
        }
        "Gemini Helium"
    } else if fw_core::direct_cli_runner::is_carbon(id) {
        if capabilities.supports_reasoning_effort != Some(false) {
            if supported_effort_levels.is_empty()
                && capabilities.supports_reasoning_effort.is_none()
            {
                inferred_effort_defaults = true;
            }
            supported_effort_levels = fw_core::direct_cli_runner::CARBON_EFFORTS.map(str::to_owned).to_vec();
        }
        "Gemini 4 Carbon"
    } else if let Some(claude_label) = crate::model_registry::claude_56_label(id)
        && crate::model_registry::is_claude_provider(provider)
    {
        if supported_effort_levels.is_empty()
            && capabilities.supports_reasoning_effort != Some(false)
        {
            supported_effort_levels = fw_core::direct_cli_runner::CLAUDE_56_EFFORTS
                .map(str::to_owned)
                .to_vec();
            inferred_effort_defaults = true;
        }
        claude_label
    } else {
        label
    };
    let tier = tier
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let supports_reasoning_effort =
        (capabilities.supports_reasoning_effort == Some(false)).then_some(false);
    Some(DiscoveredModel {
        id: id.to_owned(),
        label: label.to_owned(),
        supported_effort_levels,
        tier,
        supports_reasoning_effort,
        capabilities,
        inferred_effort_defaults,
    })
}

pub(crate) fn ready(record: &Value) -> bool {
    record["enabled"] == true
        && record["installed"] == true
        && record["status"] == "ready"
        && record.pointer("/auth/status").and_then(Value::as_str) != Some("unauthenticated")
}

fn project_t3(provider: &str, record: &Value) -> Option<ProviderDiscovery> {
    if !ready(record) {
        return None;
    }
    let fetched_at = record["checkedAt"].as_str()?.parse().ok()?;
    let models = record["models"]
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
                    matches!(
                        o["id"].as_str(),
                        Some("effort" | "reasoningEffort" | "thought_level")
                    )
                })
                .filter_map(|o| o["options"].as_array())
                .flatten()
                .filter_map(|o| o["id"].as_str())
                .map(str::to_owned);
            build_model(
                provider,
                m,
                id,
                m["name"].as_str().unwrap_or(id),
                efforts,
                m["tier"].as_str(),
            )
        })
        .collect();
    Some(ProviderDiscovery {
        models,
        fetched_at,
        live: false,
    })
}

// The CLI can fall back to bundled models. Accept only its on-disk
// authenticated discovery receipt and only mark an advanced timestamp as live.
fn refresh_codex(quota: &T3QuotaConfig, fallback: &Path) -> Option<ProviderDiscovery> {
    const ARGS: [&str; 2] = ["debug", "models"];
    #[cfg(windows)]
    let mut cmd = {
        use crate::web_host_routes::{ResolvedCliTarget, resolve_cli_target};

        match resolve_cli_target("codex", std::env::var_os("PATH").as_deref()) {
            Some(ResolvedCliTarget::Direct(exe)) => {
                let mut command = Command::new(exe);
                command.args(ARGS);
                command
            }
            Some(ResolvedCliTarget::NodeScript { node_exe, script }) => {
                let mut command = Command::new(node_exe);
                command.arg(script).args(ARGS);
                command
            }
            Some(ResolvedCliTarget::CmdShim(shim)) => {
                let Ok(command) = crate::windows_spawn::batch_command(&shim, &ARGS) else {
                    return None;
                };
                command
            }
            None => return None,
        }
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut command = Command::new("codex");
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
    let path = private.as_ref().map(|home| home.path().join("models_cache.json"));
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
    let models = data["models"]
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
                "codex",
                m,
                id,
                m["display_name"].as_str().unwrap_or(id),
                levels,
                m["tier"].as_str(),
            )
        })
        .collect();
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
        ("llama.cpp", 8080, "/v1/models"),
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

fn runtime_models(provider: &str, data: &Value) -> Vec<DiscoveredModel> {
    data["data"]
        .as_array()
        .or_else(|| data["models"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["id"].as_str().or_else(|| m["name"].as_str())?;
            build_model(provider, m, id, id, [], None)
        })
        .collect()
}

fn local_catalog(provider: &str, url: &str) -> Option<ProviderDiscovery> {
    use crate::provider_ingest::{
        HttpMethod, LoopbackIngestTransport, ProviderIngestTransport, TransportRequest,
    };
    let response = LoopbackIngestTransport
        .execute(&TransportRequest {
            method: HttpMethod::Get,
            url: url.to_owned(),
            headers: vec![],
            body: vec![],
            timeout: Duration::from_millis(300),
            max_response_bytes: 4 * 1024 * 1024,
        })
        .ok()?;
    if response.status != 200 {
        return None;
    }
    let models = runtime_models(provider, &serde_json::from_slice(&response.body).ok()?);
    (!models.is_empty()).then(|| ProviderDiscovery {
        models,
        fetched_at: Utc::now(),
        live: true,
    })
}

impl ModelCatalogProbe for LocalProbe {
    fn providers(&self) -> Vec<String> {
        let mut ids: Vec<_> = PROVIDERS.iter().map(|id| (*id).to_owned()).collect();
        ids.extend(
            self.runtimes
                .keys()
                .filter(|id| !PROVIDERS.contains(&id.as_str()))
                .cloned(),
        );
        let mut extra = Vec::new();
        let caches = self.t3_home.join("caches");
        if crate::storage::verify_dir_no_reparse(&caches).is_err() {
            return ids;
        }
        for entry in std::fs::read_dir(caches)
            .into_iter()
            .flatten()
            .flatten()
        {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if path.extension().is_none_or(|ext| ext != "json")
                || ids.iter().any(|p| p == id)
                || id.is_empty()
                || id.contains(['/', '\\', ':'])
                || self.t3_quota.codex_api_instance_id() == Some(id)
            {
                continue;
            }
            if let Some(record) = read_json(&path)
                && record["instanceId"] == id
                && project_t3(id, &record).is_some()
            {
                extra.push(id.to_owned());
            }
        }
        extra.sort();
        ids.extend(extra);
        ids
    }

    fn discover(&self, provider: &str, refresh: bool) -> Option<ProviderDiscovery> {
        if let Some(url) = self.runtimes.get(provider) {
            return local_catalog(provider, url);
        }
        let cache_id = match provider {
            fw_core::providers::CODEX_API => self.t3_quota.codex_api_instance_id()?,
            "codex" => self.t3_quota.provider_instance_id("codex"),
            "claudeAgent" => self.t3_quota.provider_instance_id("claude"),
            "antigravity" => self.t3_quota.provider_instance_id("gemini"),
            _ => provider,
        };
        // Instance IDs are configuration values, never paths or alternate streams.
        if cache_id.contains(['/', '\\', ':']) || cache_id.is_empty() {
            return None;
        }
        let record = read_json(&self.t3_home.join("caches").join(format!("{cache_id}.json")))?;
        if record.get("instanceId").is_some_and(|id| id != cache_id) {
            return None;
        }
        let cached = project_t3(provider, &record)?;
        if provider != "codex" {
            return Some(cached);
        }
        let path = self.codex_home.join("models_cache.json");
        let previous = codex_catalog(&path);
        if refresh
            && let Some(mut updated) = refresh_codex(&self.t3_quota, &path)
            && previous
                .as_ref()
                .is_none_or(|old| old.fetched_at < updated.fetched_at)
        {
            updated.live = true;
            return Some(updated);
        }
        Some(
            previous
                .filter(|p| p.fetched_at > cached.fetched_at)
                .unwrap_or(cached),
        )
    }
}

/// Handle `GET /v1/models/catalog` (`refresh = false`) or
/// `POST /v1/models/refresh` (`refresh = true`) using an injectable probe.
pub fn handle_request(probe: &impl ModelCatalogProbe, refresh: bool, body: &[u8]) -> Response {
    discover(probe, refresh, body, None, Utc::now())
}

pub(crate) fn discover(
    probe: &impl ModelCatalogProbe,
    refresh: bool,
    body: &[u8],
    models: Option<&crate::model_registry::ModelRegistry>,
    now: DateTime<Utc>,
) -> Response {
    let ids = probe.providers();
    let mut selected = None;
    if refresh && !body.is_empty() {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, untagged)]
        enum Selection {
            One { provider: String },
            All {},
        }
        match serde_json::from_slice::<Selection>(body) {
            Ok(Selection::All {}) => (),
            Ok(Selection::One { provider }) if ids.contains(&provider) => {
                selected = Some(provider);
            }
            _ => return error(400, "invalid_request"),
        }
    }
    let mut discovered = Vec::new();
    let mut invalid_provider = false;
    let mut results = Vec::with_capacity(ids.len());
    for provider in &ids {
        let should_refresh = refresh && selected.as_ref().is_none_or(|id| id == provider);
        match probe.discover(provider, should_refresh) {
            Some(d) => {
                let allowed_models: Vec<DiscoveredModel> = d
                    .models
                    .into_iter()
                    .filter(|m| !is_denied_model(&m.id))
                    .collect();
                if models.is_some() && !allowed_models.is_empty() {
                    if !crate::model_registry::valid_id(provider) {
                        invalid_provider = true;
                    } else {
                        discovered.extend(allowed_models.iter().map(|m| {
                            let mut caps = m.capabilities.clone();
                            let mut defaults = crate::model_registry::Capabilities::default();
                            if provider == "antigravity" && m.id == "gemini-helium" {
                                defaults.context_window_tokens = Some(1_000_000);
                                defaults.max_output_tokens = Some(65_536);
                                defaults.supports_vision = Some(true);
                            }
                            if caps.supports_reasoning_effort == Some(false) {
                                caps.supported_effort_levels = None;
                            } else if !m.supported_effort_levels.is_empty() {
                                if m.inferred_effort_defaults {
                                    defaults.supports_reasoning_effort.get_or_insert(true);
                                    defaults.supported_effort_levels =
                                        Some(m.supported_effort_levels.clone());
                                } else {
                                    caps.supports_reasoning_effort.get_or_insert(true);
                                    caps.supported_effort_levels =
                                        Some(m.supported_effort_levels.clone());
                                }
                            }
                            (provider.as_str(), m.id.clone(), caps, defaults)
                        }));
                    }
                }
                results.push((
                    provider.as_str(),
                    Some((d.live, d.fetched_at, allowed_models)),
                ));
            }
            None => results.push((provider.as_str(), None)),
        }
    }
    // Commit valid discoveries even when a different provider was invalid.
    let failed = !discovered.is_empty()
        && models.is_some_and(|store| store.ingest_catalog_with_defaults(discovered, now).is_err());
    if failed || invalid_provider {
        return error(503, "model_registry_unavailable");
    }
    // Refresh can spend at most one registry probe. Cached GETs never invoke
    // a runner. Probe failures leave evidence pending and the catalog usable.
    if refresh && let Some(store) = models {
        let _ = store.probe_pending(selected.as_deref(), now);
    }
    let stored_caps: std::collections::HashMap<
        (String, String),
        (crate::model_registry::Capabilities, bool),
    > = match models.map(|store| store.list()).transpose() {
        Ok(rows) => rows.unwrap_or_default(),
        Err(_) => return error(503, "model_registry_unavailable"),
    }
        .into_iter()
        .map(|m| {
            let locked = m.efficiency_profile.pinned_by_user
                || m.source == crate::model_registry::Source::UserCustom;
            ((m.provider_id, m.model_id), (m.capabilities, locked))
        })
        .collect();
    let providers: Vec<Value> = results
        .into_iter()
        .map(|(provider, entry)| match entry {
            Some((live, fetched_at, allowed_models)) => json!({
                "provider": provider,
                "available": true,
                "source": if live { "live_probe" } else { "cached" },
                "fetched_at": fetched_at,
                "models": allowed_models.iter().map(|model| {
                    let mut row = json!(model);
                    let needs_stored_efforts = model.supported_effort_levels.is_empty()
                        && model.capabilities.supports_reasoning_effort != Some(false);
                    let stored = stored_caps
                        .get(&(provider.to_owned(), model.id.clone()))
                        .filter(|(_, locked)| *locked || model.inferred_effort_defaults || needs_stored_efforts);
                    let effective_caps = match stored {
                        Some((caps, locked)) => {
                            let has_explicit_reasoning = caps.supports_reasoning_effort.is_some()
                                || caps.supported_effort_levels.is_some();
                            if caps.supports_reasoning_effort == Some(false) {
                                row["supports_reasoning_effort"] = json!(false);
                                caps
                            } else if has_explicit_reasoning {
                                if *locked
                                    && let Some(obj) = row.as_object_mut()
                                {
                                    obj.remove("supports_reasoning_effort");
                                }
                                if let Some(ref levels) = caps.supported_effort_levels {
                                    row["supported_effort_levels"] = json!(levels);
                                }
                                caps
                            } else {
                                &model.capabilities
                            }
                        }
                        None => &model.capabilities,
                    };
                    crate::model_registry::apply_model_options(
                        provider,
                        &model.id,
                        effective_caps,
                        &mut row,
                    );
                    row
                }).collect::<Vec<_>>(),
            }),
            None => json!({
                "provider": provider,
                "available": false,
                "source": "unavailable",
                "fetched_at": null,
                "models": [],
            }),
        })
        .collect();
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "providers": providers,
        }),
    )
}

pub(crate) fn respond(
    refresh: bool,
    body: &[u8],
    t3_quota: &T3QuotaConfig,
    registry: &Value,
    models: Option<&crate::model_registry::ModelRegistry>,
    now: DateTime<Utc>,
) -> Response {
    let Some(mut probe) = LocalProbe::from_env() else {
        return error(503, "home_unavailable");
    };
    probe.t3_quota = t3_quota.clone();
    probe.runtimes = runtime_urls(registry);
    discover(&probe, refresh, body, models, now)
}

#[cfg(test)]
mod tests;
