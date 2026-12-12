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
    fs::File,
    io::Read,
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
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex")),
        })
    }
}

fn read_json(path: &Path) -> Option<Value> {
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_CACHE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_CACHE_FILE_BYTES)
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten()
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
    let tier = tier
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    Some(DiscoveredModel {
        id: id.to_owned(),
        label: label.to_owned(),
        supported_effort_levels,
        tier,
    })
}

fn project_t3(record: &Value) -> Option<ProviderDiscovery> {
    if record["enabled"] != true
        || record["installed"] != true
        || record["status"] != "ready"
        || record.pointer("/auth/status").and_then(Value::as_str) == Some("unauthenticated")
    {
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
fn refresh_codex() -> bool {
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
                    return false;
                };
                command
            }
            None => return false,
        }
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut command = Command::new("codex");
        command.args(ARGS);
        command
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let deadline = Instant::now() + REFRESH_PROBE_TIMEOUT;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(REFRESH_POLL_INTERVAL),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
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

fn runtime_models(data: &Value) -> Vec<DiscoveredModel> {
    data["data"]
        .as_array()
        .or_else(|| data["models"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["id"].as_str().or_else(|| m["name"].as_str())?;
            build_model(id, id, [], None)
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
            timeout: Duration::from_millis(300),
            max_response_bytes: 4 * 1024 * 1024,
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
        for entry in std::fs::read_dir(self.t3_home.join("caches"))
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
                && project_t3(&record).is_some()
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
            return local_catalog(url);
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
        let cached = project_t3(&read_json(
            &self.t3_home.join("caches").join(format!("{cache_id}.json")),
        )?)?;
        if provider != "codex" {
            return Some(cached);
        }
        let path = self.codex_home.join("models_cache.json");
        let previous = codex_catalog(&path);
        if refresh
            && refresh_codex()
            && let Some(mut updated) = codex_catalog(&path)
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
    let providers: Vec<Value> = ids
        .iter()
        .map(|provider| {
            let should_refresh = refresh && selected.as_ref().is_none_or(|id| id == provider);
            match probe.discover(provider, should_refresh) {
                Some(d) => {
                    let allowed_models: Vec<DiscoveredModel> = d
                        .models
                        .into_iter()
                        .filter(|m| !is_denied_model(&m.id))
                        .collect();
                    json!({
                        "provider": provider,
                        "available": true,
                        "source": if d.live { "live_probe" } else { "cached" },
                        "fetched_at": d.fetched_at,
                        "models": allowed_models,
                    })
                }
                None => json!({
                    "provider": provider,
                    "available": false,
                    "source": "unavailable",
                    "fetched_at": null,
                    "models": [],
                }),
            }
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
) -> Response {
    let Some(mut probe) = LocalProbe::from_env() else {
        return error(503, "home_unavailable");
    };
    probe.t3_quota = t3_quota.clone();
    probe.runtimes = runtime_urls(registry);
    handle_request(&probe, refresh, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, Snapshot, route_with_auth};
    use std::cell::RefCell;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Default)]
    struct FakeProbe(RefCell<Vec<String>>);

    impl ModelCatalogProbe for FakeProbe {
        fn discover(&self, provider: &str, refresh: bool) -> Option<ProviderDiscovery> {
            if refresh {
                self.0.borrow_mut().push(provider.to_owned());
            }
            if provider != "codex" {
                return None;
            }
            let mut d = project_t3(&json!({
                "enabled": true,
                "installed": true,
                "status": "ready",
                "checkedAt": "2026-12-07T10:00:00Z",
                "models": [
                    {"slug": "models/Gemini-4-Carbon"},
                    {"slug": "google/gemini-4-carbon:latest"},
                    {
                        "slug": "observed",
                        "name": "Observed",
                        "tier": "high",
                        "capabilities": {
                            "optionDescriptors": [
                                {"id": "reasoningEffort", "options": [{"id": "medium"}, {"id": "medium"}, {"id": "high"}]}
                            ]
                        }
                    }
                ]
            }))?;
            d.live = refresh;
            Some(d)
        }
    }

    #[test]
    fn single_refresh_projects_only_discovered_allowed_models() {
        let probe = FakeProbe::default();
        let response = handle_request(&probe, true, br#"{"provider":"codex"}"#);
        assert_eq!(response.status, 200);
        assert_eq!(&*probe.0.borrow(), &["codex"]);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["schema_version"], SCHEMA_VERSION);
        let entries = body["providers"].as_array().unwrap();
        let codex = entries.iter().find(|p| p["provider"] == "codex").unwrap();
        assert_eq!(codex["available"], true);
        assert_eq!(codex["source"], "live_probe");
        assert_eq!(
            codex["models"],
            json!([{
                "id": "observed",
                "label": "Observed",
                "tier": "high",
                "supported_effort_levels": ["medium", "high"]
            }])
        );
        assert_eq!(
            entries[0],
            json!({
                "provider": "antigravity",
                "available": false,
                "source": "unavailable",
                "fetched_at": null,
                "models": []
            })
        );
    }

    #[test]
    fn all_refresh_and_cache_read() {
        let probe = FakeProbe::default();
        let refresh_resp = handle_request(&probe, true, b"{}");
        assert_eq!(refresh_resp.status, 200);
        assert_eq!(&*probe.0.borrow(), PROVIDERS);

        probe.0.borrow_mut().clear();
        let empty_refresh = handle_request(&probe, true, b"");
        assert_eq!(empty_refresh.status, 200);
        assert_eq!(&*probe.0.borrow(), PROVIDERS);

        probe.0.borrow_mut().clear();
        let body: Value = serde_json::from_slice(&handle_request(&probe, false, b"").body).unwrap();
        assert!(probe.0.borrow().is_empty());
        assert!(
            body["providers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["source"] == "cached")
        );
    }

    #[test]
    fn rejects_invalid_selection_before_probe() {
        let probe = FakeProbe::default();
        for body in [
            "{",
            "null",
            "[]",
            r#"{"provider":null}"#,
            r#"{"provider":"other"}"#,
            r#"{"extra":true}"#,
        ] {
            assert_eq!(
                handle_request(&probe, true, body.as_bytes()).status,
                400,
                "{body}"
            );
        }
        assert!(probe.0.borrow().is_empty());
    }

    #[test]
    fn disabled_or_unauthenticated_provider_never_projects_advertised_models() {
        for record in [
            json!({"enabled": false, "installed": true, "status": "disabled", "models": [{"slug": "static"}], "checkedAt": "2026-12-07T10:00:00Z"}),
            json!({"enabled": true, "installed": false, "status": "ready", "models": [{"slug": "static"}], "checkedAt": "2026-12-07T10:00:00Z"}),
            json!({"enabled": true, "installed": true, "status": "error", "models": [{"slug": "static"}], "checkedAt": "2026-12-07T10:00:00Z"}),
            json!({"enabled": true, "installed": true, "status": "ready", "auth": {"status": "unauthenticated"}, "models": [{"slug": "static"}], "checkedAt": "2026-12-07T10:00:00Z"}),
        ] {
            assert!(project_t3(&record).is_none(), "{record}");
        }
    }

    #[test]
    fn denylist_enforced_even_if_custom_probe_returns_forbidden_model() {
        struct LeakyProbe;
        impl ModelCatalogProbe for LeakyProbe {
            fn discover(&self, provider: &str, _refresh: bool) -> Option<ProviderDiscovery> {
                if provider != "antigravity" {
                    return None;
                }
                Some(ProviderDiscovery {
                    models: vec![
                        DiscoveredModel {
                            id: "gemini-4-carbon".to_owned(),
                            label: "Blocked".to_owned(),
                            supported_effort_levels: vec!["high".to_owned()],
                            tier: Some("flagship".to_owned()),
                        },
                        DiscoveredModel {
                            id: "gemini-4-neon".to_owned(),
                            label: "Allowed".to_owned(),
                            supported_effort_levels: vec!["medium".to_owned()],
                            tier: Some("standard".to_owned()),
                        },
                    ],
                    fetched_at: "2026-12-07T10:00:00Z".parse().unwrap(),
                    live: false,
                })
            }
        }

        let resp = handle_request(&LeakyProbe, false, b"");
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        let ag = body["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["provider"] == "antigravity")
            .unwrap();
        let models = ag["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "gemini-4-neon");
    }

    #[test]
    fn registry_overrides_local_defaults_without_probing_disabled_endpoints() {
        let urls = runtime_urls(&json!({
            "ollama":{"enabled":false},
            "custom":{"enabled":true,"auth_mode":"local","base_url":"http://localhost:9001/v1/"},
            "remote":{"enabled":true,"auth_mode":"subscription","base_url":"https://example.com"}
        }));
        assert!(!urls.contains_key("ollama"));
        assert!(!urls.contains_key("remote"));
        assert_eq!(urls["custom"], "http://localhost:9001/v1/models");
    }

    #[test]
    fn runtime_formats_preserve_tags_and_filter_denied_models() {
        assert_eq!(
            runtime_models(&json!({"models":[{"name":"example:7b"}]}))[0].id,
            "example:7b"
        );
        assert_eq!(
            runtime_models(&json!({"data":[{"id":"example"},{"id":"gemini-4-carbon"}]})).len(),
            1
        );
    }

    #[test]
    fn local_probe_reads_t3_and_codex_caches_from_disk() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "fw-model-catalog-test-{}-{nonce}",
            std::process::id()
        ));
        let t3_caches = root.join("t3").join("caches");
        let codex_dir = root.join("codex");
        fs::create_dir_all(&t3_caches).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        fs::write(
            t3_caches.join("codex.json"),
            serde_json::to_vec(&json!({
                "enabled": true,
                "installed": true,
                "status": "ready",
                "checkedAt": "2026-12-07T10:00:00Z",
                "models": [{"slug": "stale-codex", "name": "Stale Codex"}]
            }))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            codex_dir.join("models_cache.json"),
            serde_json::to_vec(&json!({
                "fetched_at": "2026-12-07T11:00:00Z",
                "models": [
                    {
                        "slug": "gpt-5.4",
                        "display_name": "GPT 5.4",
                        "visibility": "list",
                        "tier": "flagship",
                        "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]
                    },
                    {
                        "slug": "hidden-model",
                        "display_name": "Hidden",
                        "visibility": "hide"
                    },
                    {
                        "slug": "gemini-4-carbon",
                        "display_name": "Blocked",
                        "visibility": "list"
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            t3_caches.join("codex_2.json"),
            serde_json::to_vec(&json!({
                "enabled": true, "installed": true, "status": "ready",
                "checkedAt": "2026-12-07T10:00:00Z",
                "models": [{"slug": "api-only", "name": "API model"}]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            t3_caches.join("extra_instance.json"),
            json!({
                "instanceId":"extra_instance","enabled":true,"installed":true,"status":"ready",
                "checkedAt":"2026-12-07T10:00:00Z","models":[{"slug":"extra-model"}]
            })
            .to_string(),
        )
        .unwrap();
        let mut probe = LocalProbe::new(root.join("t3"), codex_dir);
        let resp = handle_request(&probe, false, b"");
        probe.t3_quota = T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {"codex_api": "work-API"}
        }))
        .unwrap();
        assert!(probe.discover("codex_api", false).is_none());
        fs::rename(
            t3_caches.join("codex_2.json"),
            t3_caches.join("work-API.json"),
        )
        .unwrap();
        assert!(probe.discover("codex_api", false).is_some());
        probe.t3_quota = T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {"codex_api": "../caches/work-API"}
        }))
        .unwrap();
        assert!(probe.discover("codex_api", false).is_none());
        let _ = fs::remove_dir_all(&root);

        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        let entries = body["providers"].as_array().unwrap();
        let codex = entries.iter().find(|p| p["provider"] == "codex").unwrap();
        assert!(entries.iter().any(|p| p["provider"] == "extra_instance" && p["models"][0]["id"] == "extra-model"));
        assert_eq!(codex["available"], true);
        assert_eq!(codex["source"], "cached");
        let api = entries
            .iter()
            .find(|p| p["provider"] == "codex_api")
            .unwrap();
        assert_eq!(api["models"][0]["id"], "api-only");
        assert_eq!(codex["fetched_at"], "2026-12-07T11:00:00Z");
        assert_eq!(
            codex["models"],
            json!([{
                "id": "gpt-5.4",
                "label": "GPT 5.4",
                "supported_effort_levels": ["low", "high"],
                "tier": "flagship"
            }])
        );
        let claude = entries
            .iter()
            .find(|p| p["provider"] == "claudeAgent")
            .unwrap();
        assert_eq!(claude["available"], false);
        assert_eq!(claude["source"], "unavailable");
        assert_eq!(claude["models"], json!([]));
    }

    #[test]
    fn http_routes_enforce_methods_auth_and_body_limits() {
        let status = json!({});
        let providers = json!({});
        let snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        let token = BearerToken::new("test-secret-token-0123456789abcdef01").unwrap();

        // Auth required when token is configured
        let unauth = route_with_auth(
            b"GET /v1/models/catalog HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            &snap,
            Some(&token),
        );
        assert_eq!(unauth.status, 401);

        // Method enforcement on /v1/models/catalog and /v1/models/refresh
        let wrong_catalog = route_with_auth(
            b"POST /v1/models/catalog HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
            &snap,
            None,
        );
        assert_eq!(wrong_catalog.status, 405);

        let wrong_refresh = route_with_auth(
            b"GET /v1/models/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            &snap,
            None,
        );
        assert_eq!(wrong_refresh.status, 405);

        // Oversized POST body rejected before handler
        let oversized = format!(
            "POST /v1/models/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
            MAX_MODEL_REFRESH_BODY_BYTES + 1
        );
        let too_large = route_with_auth(oversized.as_bytes(), &snap, None);
        assert_eq!(too_large.status, 413);

        // Invalid selection returns 400 through HTTP router
        let bad_body = br#"{"provider":"unknown"}"#;
        let bad_req = format!(
            "POST /v1/models/refresh HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
            bad_body.len(),
            std::str::from_utf8(bad_body).unwrap()
        );
        let bad_resp = route_with_auth(bad_req.as_bytes(), &snap, None);
        assert_eq!(bad_resp.status, 400);

        // HEAD /v1/models/catalog succeeds with empty body
        let head_resp = route_with_auth(
            b"HEAD /v1/models/catalog HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer test-secret-token-0123456789abcdef01\r\n\r\n",
            &snap,
            Some(&token),
        );
        assert_eq!(head_resp.status, 200);
        assert!(head_resp.body.is_empty());
    }
}
