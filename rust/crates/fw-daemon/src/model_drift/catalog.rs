//! Automated new-model and catalog-schema drift detection hook.
//!
//! Compares live-discovered provider models and effort/option schemas against
//! Orbis's static model catalog baseline, persists deduplicated drift records
//! atomically inside `model_drift_state.json` (keyed by `(provider, model_id,
//! option_signature)`), emits live [`crate::sse::LiveEvent::ModelCatalogDrift`]
//! events on [`crate::sse::EventBus`], and triggers any configured fail-safe
//! webhook / connector notification hooks.
#![forbid(unsafe_code)]

use super::{
    DriftError,
    store::ModelDriftStore,
    telemetry::valid_timestamp_ms,
};
use crate::{
    model_catalog_routes::is_denied_model,
    provider_ingest::{
        CANONICAL_EFFORT_LEVELS, HttpMethod, LoopbackIngestTransport, ProviderIngestTransport,
        TransportRequest, validate_model_id,
    },
    sse::{EventBus, LiveEvent},
    storage::{read, regular_exists_no_follow, verify_dir_no_reparse},
};
use chrono::{DateTime, Utc};
use fw_core::{
    connectors::{ConnectorConfig, ConnectorKind, prepare_outbound_notification},
    direct_cli_runner::is_valid_effort_slug,
    json::{Limits, parse_strict},
    secrets::{has_url_credentials, looks_like_raw_secret},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::Path,
    time::Duration,
};

/// Maximum persisted catalog drift records retained in `model_drift_state.json`.
pub const MAX_CATALOG_DRIFT_ENTRIES: usize = 256;
/// Upper bound on `POST /v1/models/drift/catalog/ack` request bodies (4 KiB).
pub const MAX_CATALOG_ACK_BODY_BYTES: usize = 4 * 1024;
/// Length of the hex option-signature fingerprint (64 bits = 16 lowercase hex chars).
pub const OPTION_SIGNATURE_HEX_LEN: usize = 16;
/// Length of the deterministic drift entry identifier (`mcd-` + 16 hex chars).
const DRIFT_ID_PREFIX: &str = "mcd-";
/// Maximum effort tokens tracked on a single drift record.
const MAX_DRIFT_EFFORTS: usize = 16;
/// Maximum option tokens tracked on a single drift record.
const MAX_DRIFT_OPTIONS: usize = 32;
/// Maximum length of an option token or actor identifier.
const MAX_OPTION_TOKEN_LEN: usize = 64;
/// Short outbound webhook timeout so hook delivery never stalls discovery.
const WEBHOOK_NOTIFY_TIMEOUT: Duration = Duration::from_millis(1500);
/// Maximum response bytes read back from a webhook notification target (4 KiB).
const WEBHOOK_NOTIFY_MAX_RESPONSE_BYTES: usize = 4 * 1024;
/// Maximum size of `<state_dir>/connectors.json` inspected by the default webhook hook (256 KiB).
const MAX_CONNECTORS_FILE_BYTES: usize = 256 * 1024;

/// Whether a live catalog observation is a brand-new model ID or a schema change
/// on an already-known static model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogDriftKind {
    NewModel,
    SchemaChanged,
}

impl CatalogDriftKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NewModel => "new_model",
            Self::SchemaChanged => "schema_changed",
        }
    }
}

/// One live-discovered `(provider, model_id)` observation fed into the drift hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogObservation {
    pub provider: String,
    pub model_id: String,
    pub observed_efforts: Vec<String>,
    pub observed_options: Vec<String>,
}

/// Persisted, deduplicated catalog drift record stored in `model_drift_state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogDriftEntry {
    pub id: String,
    pub provider: String,
    pub model_id: String,
    pub option_signature: String,
    pub kind: CatalogDriftKind,
    #[serde(default)]
    pub observed_efforts: Vec<String>,
    #[serde(default)]
    pub missing_efforts: Vec<String>,
    #[serde(default)]
    pub new_options: Vec<String>,
    pub detected_at: String,
    pub detected_at_ms: i64,
    pub acknowledged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_by: Option<String>,
}

/// Request payload for `POST /v1/models/drift/catalog/ack`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogDriftAckRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub option_signature: Option<String>,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub actor: Option<String>,
}

/// Result of `POST /v1/models/drift/catalog/ack`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CatalogDriftAckResult {
    pub acknowledged_count: usize,
    pub unacknowledged_count: usize,
}

/// Fail-safe notification hook invoked once per newly recorded catalog drift entry.
pub trait CatalogDriftHook: Send + Sync {
    fn notify(&self, entry: &CatalogDriftEntry);
}

#[derive(Debug, Clone, Copy)]
struct StaticModelSchema {
    efforts: &'static [&'static str],
    options: &'static [&'static str],
}

const CLAUDE_5_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max", "ultrathink"];
const CLAUDE_4_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const CLAUDE_OPTIONS: &[&str] = &["effort"];
const CODEX_ASTRA_63_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max", "ultra", "persistent"];
const CODEX_ULTRA_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max", "ultra"];
const CODEX_BASE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const CODEX_OPTIONS: &[&str] = &["reasoningEffort", "effort"];
const GEMINI_NEON_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];
const GEMINI_CARBON_EFFORTS: &[&str] = &["low", "medium", "high"];
const GEMINI_OPTIONS: &[&str] = &["thought_level", "effort"];
const EMPTY_SLICE: &[&str] = &[];

/// Look up Orbis's known static schema for a model ID (normalizing optional
/// `provider/` prefix and `:tag` suffix).
fn known_static_schema(model_id: &str) -> Option<StaticModelSchema> {
    let lower = model_id.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    let base = tail.split(':').next().unwrap_or(tail);
    match base {
        "claude-opus-5-5" | "claude-sonnet-5-5" | "claude-haiku-5-5" | "claude-fable-5-2" => {
            Some(StaticModelSchema {
                efforts: CLAUDE_5_EFFORTS,
                options: CLAUDE_OPTIONS,
            })
        }
        "claude-opus-4-6" | "claude-opus-4" | "claude-sonnet-4-5" | "claude-sonnet-4" => {
            Some(StaticModelSchema {
                efforts: CLAUDE_4_EFFORTS,
                options: CLAUDE_OPTIONS,
            })
        }
        "gpt-6.3-astra" => Some(StaticModelSchema {
            efforts: CODEX_ASTRA_63_EFFORTS,
            options: CODEX_OPTIONS,
        }),
        "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.1-terra" => Some(StaticModelSchema {
            efforts: CODEX_ULTRA_EFFORTS,
            options: CODEX_OPTIONS,
        }),
        "gpt-6-luna" => Some(StaticModelSchema {
            efforts: CODEX_BASE_EFFORTS,
            options: CODEX_OPTIONS,
        }),
        "gemini-4-neon" | "gemini-pro-orchestrator-neon" | "gemini-helium" | "gemini-4-hydrogen" => {
            Some(StaticModelSchema {
                efforts: GEMINI_NEON_EFFORTS,
                options: GEMINI_OPTIONS,
            })
        }
        "gemini-4-carbon" => Some(StaticModelSchema {
            efforts: GEMINI_CARBON_EFFORTS,
            options: GEMINI_OPTIONS,
        }),
        "bonsai-2.5-27b" => Some(StaticModelSchema {
            efforts: EMPTY_SLICE,
            options: EMPTY_SLICE,
        }),
        other if other == crate::native_harness::DEFAULT_QWEN4_LOCAL_MODEL => {
            Some(StaticModelSchema {
                efforts: EMPTY_SLICE,
                options: EMPTY_SLICE,
            })
        }
        _ => None,
    }
}

fn is_valid_provider_token(provider: &str) -> bool {
    let bytes = provider.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !provider.contains("..")
}

fn is_valid_option_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    (1..=MAX_OPTION_TOKEN_LEN).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        && !looks_like_raw_secret(token, false)
}

fn is_valid_actor(actor: &str) -> bool {
    let trimmed = actor.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAX_OPTION_TOKEN_LEN
        && !trimmed.chars().any(char::is_control)
        && !looks_like_raw_secret(trimmed, false)
}

/// Normalize observed effort tokens into a sorted, deduplicated list of safe slugs.
fn normalize_efforts(raw: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in raw {
        let lower = item.trim().to_ascii_lowercase();
        if is_valid_effort_slug(&lower) {
            set.insert(lower);
        }
    }
    set.into_iter().take(MAX_DRIFT_EFFORTS).collect()
}

/// Normalize observed option keys into a sorted, deduplicated list of safe tokens.
fn normalize_options(raw: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in raw {
        let trimmed = item.trim();
        if is_valid_option_token(trimmed) {
            set.insert(trimmed.to_owned());
        }
    }
    set.into_iter().take(MAX_DRIFT_OPTIONS).collect()
}

/// Compute a deterministic 16-char lowercase hex signature over normalized
/// efforts and option keys so the same `(provider, model_id, option_signature)`
/// triggers once and only re-fires when the model's option schema changes.
#[must_use]
pub fn compute_option_signature(efforts: &[String], options: &[String]) -> String {
    let payload = json!({
        "efforts": normalize_efforts(efforts),
        "options": normalize_options(options),
    });
    let digest = Sha256::digest(payload.to_string().as_bytes());
    hex::encode(&digest[..OPTION_SIGNATURE_HEX_LEN / 2])
}

fn compute_entry_id(provider: &str, model_id: &str, option_signature: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(provider.as_bytes());
    hasher.update(b"::");
    hasher.update(model_id.as_bytes());
    hasher.update(b"::");
    hasher.update(option_signature.as_bytes());
    let digest = hasher.finalize();
    format!("{DRIFT_ID_PREFIX}{}", hex::encode(&digest[..8]))
}

/// Validate an optional `catalog_drift_webhook_url` setting.
///
/// Accepts only `http://` loopback targets (`127.0.0.1`, `localhost`, `[::1]`)
/// or `https://` targets without credentials, query strings, fragments,
/// backslashes, control characters, or raw secrets.
pub(crate) fn validate_webhook_url(raw: &str) -> Result<String, DriftError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains(['?', '#', '@', '\\'])
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || has_url_credentials(trimmed)
        || looks_like_raw_secret(trimmed, false)
    {
        return Err(DriftError::InvalidInput("invalid_catalog_drift_webhook_url"));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(DriftError::InvalidInput("invalid_catalog_drift_webhook_url"));
    };
    let host = rest.split('/').next().unwrap_or_default();
    let valid_host = match scheme {
        "https" => crate::http::parse_authority(host).is_some(),
        "http" => crate::http::is_strict_loopback_host(Some(host)),
        _ => false,
    };
    if !valid_host {
        return Err(DriftError::InvalidInput("invalid_catalog_drift_webhook_url"));
    }
    Ok(trimmed.to_owned())
}

impl CatalogDriftEntry {
    pub(crate) fn validate(&self) -> Result<(), DriftError> {
        let hex_ok = |s: &str, len: usize| {
            s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        };
        if !self
            .id
            .strip_prefix(DRIFT_ID_PREFIX)
            .is_some_and(|h| hex_ok(h, 16))
            || !is_valid_provider_token(&self.provider)
            || validate_model_id(&self.model_id).is_err()
            || !hex_ok(&self.option_signature, OPTION_SIGNATURE_HEX_LEN)
            || self.observed_efforts.len() > MAX_DRIFT_EFFORTS
            || self.missing_efforts.len() > MAX_DRIFT_EFFORTS
            || self.new_options.len() > MAX_DRIFT_OPTIONS
            || !self.observed_efforts.iter().all(|e| is_valid_effort_slug(e))
            || !self.missing_efforts.iter().all(|e| is_valid_effort_slug(e))
            || !self.new_options.iter().all(|o| is_valid_option_token(o))
            || !valid_timestamp_ms(self.detected_at_ms)
            || DateTime::parse_from_rfc3339(&self.detected_at).is_err()
            || self
                .acknowledged_at
                .as_deref()
                .is_some_and(|ts| DateTime::parse_from_rfc3339(ts).is_err())
            || self
                .acknowledged_by
                .as_deref()
                .is_some_and(|actor| !is_valid_actor(actor))
        {
            return Err(DriftError::StoreUnavailable);
        }
        Ok(())
    }

    /// Build the typed SSE event emitted on [`EventBus`] for this entry.
    #[must_use]
    pub fn to_live_event(&self) -> LiveEvent {
        LiveEvent::ModelCatalogDrift {
            provider: self.provider.clone(),
            model_id: self.model_id.clone(),
            kind: self.kind.as_str().to_owned(),
            missing_efforts: self.missing_efforts.clone(),
            new_options: self.new_options.clone(),
            detected_at: self.detected_at.clone(),
        }
    }
}

/// Evaluate one live observation against Orbis's static model catalog.
/// Returns `None` when the model matches the static schema with no new efforts
/// or options, or when the observation is invalid/denied.
#[must_use]
pub fn evaluate_observation(
    obs: &CatalogObservation,
    now: DateTime<Utc>,
) -> Option<CatalogDriftEntry> {
    let provider = obs.provider.trim();
    let model_id = obs.model_id.trim();
    if !is_valid_provider_token(provider)
        || is_denied_model(model_id)
        || validate_model_id(model_id).is_err()
    {
        return None;
    }

    let observed_efforts = normalize_efforts(&obs.observed_efforts);
    let observed_options = normalize_options(&obs.observed_options);
    let option_signature = compute_option_signature(&observed_efforts, &observed_options);

    let (kind, missing_efforts, new_options) = match known_static_schema(model_id) {
        None => {
            let missing_efforts: Vec<String> = observed_efforts
                .iter()
                .filter(|e| !CANONICAL_EFFORT_LEVELS.contains(&e.as_str()))
                .cloned()
                .collect();
            let new_options: Vec<String> = observed_options
                .iter()
                .filter(|opt| {
                    !matches!(
                        opt.as_str(),
                        "effort" | "reasoningEffort" | "thought_level"
                    )
                })
                .cloned()
                .collect();
            (CatalogDriftKind::NewModel, missing_efforts, new_options)
        }
        Some(schema) => {
            let missing_efforts: Vec<String> = observed_efforts
                .iter()
                .filter(|e| !schema.efforts.iter().any(|k| k.eq_ignore_ascii_case(e)))
                .cloned()
                .collect();
            let new_options: Vec<String> = observed_options
                .iter()
                .filter(|opt| !schema.options.iter().any(|k| k.eq_ignore_ascii_case(opt)))
                .cloned()
                .collect();
            if missing_efforts.is_empty() && new_options.is_empty() {
                return None;
            }
            (CatalogDriftKind::SchemaChanged, missing_efforts, new_options)
        }
    };

    Some(CatalogDriftEntry {
        id: compute_entry_id(provider, model_id, &option_signature),
        provider: provider.to_owned(),
        model_id: model_id.to_owned(),
        option_signature,
        kind,
        observed_efforts,
        missing_efforts,
        new_options,
        detected_at: now.to_rfc3339(),
        detected_at_ms: now.timestamp_millis(),
        acknowledged: false,
        acknowledged_at: None,
        acknowledged_by: None,
    })
}

fn dedup_matches(existing: &CatalogDriftEntry, candidate: &CatalogDriftEntry) -> bool {
    existing.provider == candidate.provider
        && existing.model_id == candidate.model_id
        && existing.option_signature == candidate.option_signature
}

fn make_catalog_room(entries: &mut Vec<CatalogDriftEntry>) {
    while entries.len() >= MAX_CATALOG_DRIFT_ENTRIES {
        let evict_idx = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.acknowledged)
            .min_by_key(|(_, e)| e.detected_at_ms)
            .map(|(i, _)| i)
            .or_else(|| {
                entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, e)| e.detected_at_ms)
                    .map(|(i, _)| i)
            });
        match evict_idx {
            Some(idx) => {
                entries.remove(idx);
            }
            None => return,
        }
    }
}

/// Fail-safe delivery of a catalog drift alert to configured webhook endpoints
/// (`DriftConfig.catalog_drift_webhook_url` and enabled, non-approval-gated
/// notification connectors in `<state_dir>/connectors.json`).
fn dispatch_configured_webhooks(
    state_dir: &Path,
    configured_url: Option<&str>,
    entry: &CatalogDriftEntry,
    transport: &dyn ProviderIngestTransport,
) {
    let mut urls: Vec<String> = Vec::new();
    if let Some(url) = configured_url.filter(|u| !u.is_empty())
        && validate_webhook_url(url).is_ok()
    {
        urls.push(url.to_owned());
    }
    urls.extend(load_auto_connector_webhook_urls(state_dir, entry));

    if urls.is_empty() {
        return;
    }

    let payload = json!({
        "event": "model_catalog_drift",
        "id": entry.id,
        "provider": entry.provider,
        "model_id": entry.model_id,
        "option_signature": entry.option_signature,
        "kind": entry.kind,
        "missing_efforts": entry.missing_efforts,
        "new_options": entry.new_options,
        "detected_at": entry.detected_at,
    });
    let Ok(body) = serde_json::to_vec(&payload) else {
        return;
    };

    let mut seen = BTreeSet::new();
    for url in urls {
        if !seen.insert(url.clone()) {
            continue;
        }
        let req = TransportRequest {
            method: HttpMethod::Post,
            url,
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body: body.clone(),
            timeout: WEBHOOK_NOTIFY_TIMEOUT,
            max_response_bytes: WEBHOOK_NOTIFY_MAX_RESPONSE_BYTES,
        };
        // Fail-safe: webhook transport errors or non-2xx statuses must never break discovery.
        let _ = transport.execute(&req);
    }
}

/// Read `<state_dir>/connectors.json` for enabled `notification_sink` entries
/// with `requireHumanApproval == false` and validate them through
/// [`prepare_outbound_notification`] before returning their endpoint URLs.
fn load_auto_connector_webhook_urls(state_dir: &Path, entry: &CatalogDriftEntry) -> Vec<String> {
    if verify_dir_no_reparse(state_dir).is_err() {
        return Vec::new();
    }
    let path = state_dir.join("connectors.json");
    if !regular_exists_no_follow(&path).unwrap_or(false) {
        return Vec::new();
    }
    let Ok(bytes) = read(&path, MAX_CONNECTORS_FILE_BYTES) else {
        return Vec::new();
    };
    let limits = Limits {
        max_bytes: MAX_CONNECTORS_FILE_BYTES,
        ..Limits::default()
    };
    let Ok(doc) = parse_strict(&bytes, limits) else {
        return Vec::new();
    };
    let Some(items) = doc.get("connectors").and_then(Value::as_array) else {
        return Vec::new();
    };

    let title = format!("Model catalog drift: {}/{}", entry.provider, entry.model_id);
    let summary = format!(
        "kind={} missing_efforts={:?} new_options={:?}",
        entry.kind.as_str(),
        entry.missing_efforts,
        entry.new_options
    );
    let mut urls = Vec::new();
    for item in items {
        if item["kind"].as_str() != Some("notification_sink")
            || item["enabled"].as_bool() != Some(true)
            || item["requireHumanApproval"].as_bool() != Some(false)
        {
            continue;
        }
        let Some(url) = item["endpointUrl"].as_str().filter(|u| !u.is_empty()) else {
            continue;
        };
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let Some(adapter) = item["providerId"].as_str() else {
            continue;
        };
        let cfg = ConnectorConfig {
            id: id.to_owned(),
            kind: ConnectorKind::Messaging,
            adapter: adapter.to_owned(),
            enabled: true,
            require_human_approval: false,
            endpoint_url: Some(url.to_owned()),
            secret_env_var: item["credentialEnv"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            events: vec!["model_catalog_drift".to_owned()],
            redact_payloads: item["redactPayloads"].as_bool().unwrap_or(true),
        };
        if prepare_outbound_notification(&cfg, "model_catalog_drift", &title, &summary, false, None)
            .is_ok()
            && validate_webhook_url(url).is_ok()
        {
            urls.push(url.to_owned());
        }
    }
    urls
}

impl ModelDriftStore {
    /// Inspect live-discovered catalog models, persist any newly detected
    /// `(provider, model_id, option_signature)` entries atomically, emit
    /// [`LiveEvent::ModelCatalogDrift`] on `events`, and invoke any configured
    /// notification hook fail-safely.
    ///
    /// Returns only the newly detected entries recorded by this call.
    pub fn observe_catalog_models(
        &self,
        observations: &[CatalogObservation],
        now: DateTime<Utc>,
        events: Option<&EventBus>,
    ) -> Result<Vec<CatalogDriftEntry>, DriftError> {
        let now_ms = now.timestamp_millis();
        if !valid_timestamp_ms(now_ms) {
            return Err(DriftError::InvalidInput("invalid_timestamp"));
        }
        let mut candidates = Vec::new();
        for obs in observations {
            if let Some(entry) = evaluate_observation(obs, now)
                && !candidates.iter().any(|c| dedup_matches(c, &entry))
            {
                candidates.push(entry);
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        // Fast lock-free preflight: avoid acquiring the sidecar write lock when
        // every candidate signature is already persisted.
        if let Ok(existing) = self.load()
            && candidates
                .iter()
                .all(|c| existing.catalog_drift.iter().any(|e| dedup_matches(e, c)))
        {
            return Ok(Vec::new());
        }

        let (recorded, webhook_url) = {
            let _g = self.guard()?;
            let mut file = self.load_unlocked()?;
            let mut newly_recorded = Vec::new();
            for candidate in candidates {
                if file.catalog_drift.iter().any(|e| dedup_matches(e, &candidate)) {
                    continue;
                }
                make_catalog_room(&mut file.catalog_drift);
                file.catalog_drift.push(candidate.clone());
                newly_recorded.push(candidate);
            }
            let webhook_url = file.config.catalog_drift_webhook_url.clone();
            if !newly_recorded.is_empty() {
                self.save_unlocked(&mut file, now_ms)?;
            }
            (newly_recorded, webhook_url)
        };

        for entry in &recorded {
            if let Some(bus) = events {
                bus.publish(entry.to_live_event());
            }
            self.notify_catalog_hook(entry, webhook_url.as_deref());
        }
        Ok(recorded)
    }

    fn notify_catalog_hook(&self, entry: &CatalogDriftEntry, webhook_url: Option<&str>) {
        if let Some(hook) = self.catalog_hook() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                hook.notify(entry);
            }));
        }
        let default_transport = LoopbackIngestTransport;
        let transport = self
            .webhook_transport()
            .unwrap_or(&default_transport);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dispatch_configured_webhooks(self.state_dir(), webhook_url, entry, transport);
        }));
    }

    /// Mark matching catalog drift entries as acknowledged atomically.
    pub fn acknowledge_catalog_drift(
        &self,
        req: &CatalogDriftAckRequest,
        now: DateTime<Utc>,
    ) -> Result<CatalogDriftAckResult, DriftError> {
        let now_ms = now.timestamp_millis();
        if !valid_timestamp_ms(now_ms) {
            return Err(DriftError::InvalidInput("invalid_timestamp"));
        }
        if let Some(ref actor) = req.actor
            && !is_valid_actor(actor)
        {
            return Err(DriftError::InvalidInput("invalid_actor"));
        }
        let has_id = req.id.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_pair = req.provider.is_some() || req.model_id.is_some();
        if !req.all && !has_id && !has_pair {
            return Err(DriftError::InvalidInput("missing_ack_selector"));
        }
        if has_pair && (req.provider.is_none() || req.model_id.is_none()) {
            return Err(DriftError::InvalidInput("incomplete_model_selector"));
        }
        if let Some(ref provider) = req.provider
            && !is_valid_provider_token(provider)
        {
            return Err(DriftError::InvalidInput("invalid_provider_id"));
        }
        if let Some(ref model_id) = req.model_id
            && validate_model_id(model_id).is_err()
        {
            return Err(DriftError::InvalidInput("invalid_model_id"));
        }

        let _g = self.guard()?;
        let mut file = self.load_unlocked()?;
        let ack_ts = now.to_rfc3339();
        let actor = req.actor.as_deref().map(|a| a.trim().to_owned());
        let mut acknowledged_count = 0usize;

        for entry in &mut file.catalog_drift {
            if entry.acknowledged {
                continue;
            }
            let matched = req.all
                || req.id.as_deref().is_some_and(|id| entry.id == id.trim())
                || (req.provider.as_deref() == Some(entry.provider.as_str())
                    && req.model_id.as_deref() == Some(entry.model_id.as_str())
                    && req
                        .option_signature
                        .as_deref()
                        .is_none_or(|sig| entry.option_signature == sig.trim()));
            if matched {
                entry.acknowledged = true;
                entry.acknowledged_at = Some(ack_ts.clone());
                entry.acknowledged_by = actor.clone();
                acknowledged_count += 1;
            }
        }

        if acknowledged_count > 0 {
            self.save_unlocked(&mut file, now_ms)?;
        }
        let unacknowledged_count = file
            .catalog_drift
            .iter()
            .filter(|e| !e.acknowledged)
            .count();
        Ok(CatalogDriftAckResult {
            acknowledged_count,
            unacknowledged_count,
        })
    }

    /// Return all unacknowledged catalog drift entries from persisted state.
    pub fn unacknowledged_catalog_drift(&self) -> Result<Vec<CatalogDriftEntry>, DriftError> {
        let file = self.load()?;
        Ok(file
            .catalog_drift
            .into_iter()
            .filter(|e| !e.acknowledged)
            .collect())
    }
}
