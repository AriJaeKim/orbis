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
    provider_ingest::{CANONICAL_EFFORT_LEVELS, LoopbackIngestTransport, validate_model_id},
    sse::{EventBus, LiveEvent},
};
use chrono::{DateTime, Utc};
use fw_core::{direct_cli_runner::is_valid_effort_slug, secrets::looks_like_raw_secret};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    time::Instant,
};

#[path = "catalog_ack.rs"]
mod ack;
#[path = "catalog_dedup.rs"]
mod dedup;
#[path = "catalog_webhook.rs"]
mod webhook;
pub use ack::{CatalogDriftAckRequest, CatalogDriftAckResult};
pub use dedup::{
    MAX_CATALOG_DRIFT_ENTRIES, MAX_CATALOG_DRIFT_SEEN_IDS, MAX_CATALOG_DRIFT_SNAPSHOT_DIGESTS,
    SEEN_OVERFLOW_HEX_LEN, SNAPSHOT_DIGEST_HEX_LEN,
};
pub(crate) use dedup::{is_valid_seen_overflow_hex, is_valid_snapshot_digest};
use dedup::{
    SeenOverflowFilter, compute_snapshot_digest, fit_catalog_drift_within_budget,
    make_catalog_room, record_seen_id, record_snapshot_digest,
};
pub(crate) use webhook::validate_webhook_url;
#[cfg(test)]
pub(crate) use webhook::MAX_WEBHOOK_TARGETS_PER_NOTIFICATION;

/// Upper bound on `POST /v1/models/drift/catalog/ack` request bodies (16 KiB,
/// enough for bulk acknowledging up to [`MAX_CATALOG_DRIFT_ENTRIES`] explicit IDs).
pub const MAX_CATALOG_ACK_BODY_BYTES: usize = 16 * 1024;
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

/// Normalize all observed effort tokens into a sorted, deduplicated list of
/// safe slugs WITHOUT truncating before signature hashing or schema diffing.
fn normalize_efforts_all(raw: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in raw {
        let lower = item.trim().to_ascii_lowercase();
        if is_valid_effort_slug(&lower) {
            set.insert(lower);
        }
    }
    set.into_iter().collect()
}

/// Normalize all observed option keys into a sorted, deduplicated list of safe
/// tokens WITHOUT truncating before signature hashing or schema diffing.
fn normalize_options_all(raw: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in raw {
        let trimmed = item.trim();
        if is_valid_option_token(trimmed) {
            set.insert(trimmed.to_owned());
        }
    }
    set.into_iter().collect()
}

fn option_signature_from_normalized(efforts: &[String], options: &[String]) -> String {
    let payload = json!({
        "efforts": efforts,
        "options": options,
    });
    let digest = Sha256::digest(payload.to_string().as_bytes());
    hex::encode(&digest[..OPTION_SIGNATURE_HEX_LEN / 2])
}

/// Compute a deterministic 16-char lowercase hex signature over the full
/// normalized effort and option sets (never truncating prior to hashing) so
/// changes beyond stored display caps cannot collide or mask drift.
#[must_use]
pub fn compute_option_signature(efforts: &[String], options: &[String]) -> String {
    let all_efforts = normalize_efforts_all(efforts);
    let all_options = normalize_options_all(options);
    option_signature_from_normalized(&all_efforts, &all_options)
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

pub(crate) fn is_valid_entry_id(id: &str) -> bool {
    id.strip_prefix(DRIFT_ID_PREFIX).is_some_and(|h| {
        h.len() == 16 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

pub(crate) fn is_valid_option_signature(sig: &str) -> bool {
    sig.len() == OPTION_SIGNATURE_HEX_LEN
        && sig.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl CatalogDriftEntry {
    pub(crate) fn validate(&self) -> Result<(), DriftError> {
        if !is_valid_entry_id(&self.id)
            || !is_valid_provider_token(&self.provider)
            || validate_model_id(&self.model_id).is_err()
            || !is_valid_option_signature(&self.option_signature)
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

struct NormalizedObservation<'a> {
    provider: &'a str,
    model_id: &'a str,
    all_efforts: Vec<String>,
    all_options: Vec<String>,
    option_signature: String,
}

fn normalize_observation(obs: &CatalogObservation) -> Option<NormalizedObservation<'_>> {
    let provider = obs.provider.trim();
    let model_id = obs.model_id.trim();
    if !is_valid_provider_token(provider)
        || is_denied_model(model_id)
        || validate_model_id(model_id).is_err()
    {
        return None;
    }
    let all_efforts = normalize_efforts_all(&obs.observed_efforts);
    let all_options = normalize_options_all(&obs.observed_options);
    let option_signature = option_signature_from_normalized(&all_efforts, &all_options);
    Some(NormalizedObservation {
        provider,
        model_id,
        all_efforts,
        all_options,
        option_signature,
    })
}

fn evaluate_normalized(
    norm: &NormalizedObservation<'_>,
    now: DateTime<Utc>,
) -> Option<CatalogDriftEntry> {
    let (kind, missing_efforts, new_options) = match known_static_schema(norm.model_id) {
        None => {
            let missing_efforts: Vec<String> = norm
                .all_efforts
                .iter()
                .filter(|e| !CANONICAL_EFFORT_LEVELS.contains(&e.as_str()))
                .take(MAX_DRIFT_EFFORTS)
                .cloned()
                .collect();
            let new_options: Vec<String> = norm
                .all_options
                .iter()
                .filter(|opt| {
                    !matches!(
                        opt.as_str(),
                        "effort" | "reasoningEffort" | "thought_level"
                    )
                })
                .take(MAX_DRIFT_OPTIONS)
                .cloned()
                .collect();
            (CatalogDriftKind::NewModel, missing_efforts, new_options)
        }
        Some(schema) => {
            let missing_efforts: Vec<String> = norm
                .all_efforts
                .iter()
                .filter(|e| !schema.efforts.iter().any(|k| k.eq_ignore_ascii_case(e)))
                .take(MAX_DRIFT_EFFORTS)
                .cloned()
                .collect();
            let new_options: Vec<String> = norm
                .all_options
                .iter()
                .filter(|opt| !schema.options.iter().any(|k| k.eq_ignore_ascii_case(opt)))
                .take(MAX_DRIFT_OPTIONS)
                .cloned()
                .collect();
            if missing_efforts.is_empty() && new_options.is_empty() {
                return None;
            }
            (CatalogDriftKind::SchemaChanged, missing_efforts, new_options)
        }
    };

    let observed_efforts: Vec<String> = norm
        .all_efforts
        .iter()
        .take(MAX_DRIFT_EFFORTS)
        .cloned()
        .collect();

    Some(CatalogDriftEntry {
        id: compute_entry_id(norm.provider, norm.model_id, &norm.option_signature),
        provider: norm.provider.to_owned(),
        model_id: norm.model_id.to_owned(),
        option_signature: norm.option_signature.clone(),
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

/// Evaluate one live observation against Orbis's static model catalog.
/// Returns `None` when the model matches the static schema with no new efforts
/// or options, or when the observation is invalid/denied.
#[must_use]
pub fn evaluate_observation(
    obs: &CatalogObservation,
    now: DateTime<Utc>,
) -> Option<CatalogDriftEntry> {
    let norm = normalize_observation(obs)?;
    evaluate_normalized(&norm, now)
}

#[derive(Default)]
struct LiveModelEfforts {
    all_efforts: BTreeSet<String>,
    capped_by_sig: HashMap<String, Vec<String>>,
}

fn desired_observed_efforts(entry: &CatalogDriftEntry, live: &LiveModelEfforts) -> Vec<String> {
    if let Some(capped) = live.capped_by_sig.get(&entry.option_signature) {
        return capped.clone();
    }
    entry
        .observed_efforts
        .iter()
        .filter(|e| live.all_efforts.contains(e.as_str()))
        .cloned()
        .collect()
}

fn needs_effort_sync(
    entries: &[CatalogDriftEntry],
    live_by_model: &HashMap<(String, String), LiveModelEfforts>,
) -> bool {
    entries.iter().any(|entry| {
        live_by_model
            .get(&(entry.provider.clone(), entry.model_id.clone()))
            .is_some_and(|live| entry.observed_efforts != desired_observed_efforts(entry, live))
    })
}

fn sync_observed_efforts(
    entries: &mut [CatalogDriftEntry],
    live_by_model: &HashMap<(String, String), LiveModelEfforts>,
) -> bool {
    let mut changed = false;
    for entry in entries {
        if let Some(live) = live_by_model.get(&(entry.provider.clone(), entry.model_id.clone())) {
            let desired = desired_observed_efforts(entry, live);
            if entry.observed_efforts != desired {
                entry.observed_efforts = desired;
                changed = true;
            }
        }
    }
    changed
}

impl ModelDriftStore {
    /// Inspect live-discovered catalog models, persist any newly detected
    /// `(provider, model_id, option_signature)` entries atomically, prune any
    /// stale withdrawn efforts from persisted entries for observed models,
    /// emit [`LiveEvent::ModelCatalogDrift`] on `events`, and invoke any
    /// configured notification hook fail-safely.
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
        let mut batch_keys = HashSet::new();
        let mut snapshot_entries: Vec<(String, String, String)> = Vec::new();
        let mut live_by_model: HashMap<(String, String), LiveModelEfforts> = HashMap::new();

        for obs in observations {
            let Some(norm) = normalize_observation(obs) else {
                continue;
            };
            snapshot_entries.push((
                norm.provider.to_owned(),
                norm.model_id.to_owned(),
                norm.option_signature.clone(),
            ));
            let live = live_by_model
                .entry((norm.provider.to_owned(), norm.model_id.to_owned()))
                .or_default();
            live.all_efforts.extend(norm.all_efforts.iter().cloned());
            live.capped_by_sig
                .entry(norm.option_signature.clone())
                .or_insert_with(|| {
                    norm.all_efforts
                        .iter()
                        .take(MAX_DRIFT_EFFORTS)
                        .cloned()
                        .collect()
                });
            if let Some(entry) = evaluate_normalized(&norm, now)
                && batch_keys.insert((
                    entry.provider.clone(),
                    entry.model_id.clone(),
                    entry.option_signature.clone(),
                ))
            {
                candidates.push(entry);
            }
        }
        if snapshot_entries.is_empty() {
            return Ok(Vec::new());
        }

        let snapshot_key_refs: Vec<(&str, &str, &str)> = snapshot_entries
            .iter()
            .map(|(p, m, s)| (p.as_str(), m.as_str(), s.as_str()))
            .collect();
        let snapshot_digest = compute_snapshot_digest(&snapshot_key_refs);

        // Fast lock-free preflight: short-circuit unchanged catalog snapshots
        // and fully-seen batches ONLY when no persisted drift entry needs
        // stale withdrawn efforts pruned or restored.
        if let Ok(existing) = self.load() {
            let sync_needed = needs_effort_sync(&existing.catalog_drift, &live_by_model);
            if !sync_needed {
                if candidates.is_empty()
                    || existing
                        .catalog_drift_snapshot_digests
                        .iter()
                        .any(|d| d == &snapshot_digest)
                {
                    return Ok(Vec::new());
                }
                let overflow = SeenOverflowFilter::from_hex(
                    existing.catalog_drift_seen_overflow.as_deref(),
                )?;
                let existing_ids: HashSet<&str> = existing
                    .catalog_drift_seen_ids
                    .iter()
                    .map(String::as_str)
                    .collect();
                let existing_keys: HashSet<(&str, &str, &str)> = existing
                    .catalog_drift
                    .iter()
                    .map(|e| {
                        (
                            e.provider.as_str(),
                            e.model_id.as_str(),
                            e.option_signature.as_str(),
                        )
                    })
                    .collect();
                if candidates.iter().all(|c| {
                    existing_ids.contains(c.id.as_str())
                        || overflow.contains(c.id.as_str())
                        || existing_keys.contains(&(
                            c.provider.as_str(),
                            c.model_id.as_str(),
                            c.option_signature.as_str(),
                        ))
                }) {
                    return Ok(Vec::new());
                }
            }
        }

        let (recorded, webhook_url) = {
            let _g = self.guard()?;
            let mut file = self.load_unlocked()?;
            let mut overflow =
                SeenOverflowFilter::from_hex(file.catalog_drift_seen_overflow.as_deref())?;
            let efforts_synced = sync_observed_efforts(&mut file.catalog_drift, &live_by_model);
            let snapshot_seen = file
                .catalog_drift_snapshot_digests
                .iter()
                .any(|d| d == &snapshot_digest);

            // Classify all candidates against the pre-mutation seen ledger and
            // overflow filter first so inserting unseen entries never cascades
            // FIFO eviction across the rest of the same pass.
            let newly_recorded: Vec<CatalogDriftEntry> = if candidates.is_empty() || snapshot_seen {
                Vec::new()
            } else {
                let initial_seen: HashSet<&str> = file
                    .catalog_drift_seen_ids
                    .iter()
                    .map(String::as_str)
                    .collect();
                let initial_keys: HashSet<(&str, &str, &str)> = file
                    .catalog_drift
                    .iter()
                    .map(|e| {
                        (
                            e.provider.as_str(),
                            e.model_id.as_str(),
                            e.option_signature.as_str(),
                        )
                    })
                    .collect();
                candidates
                    .into_iter()
                    .filter(|c| {
                        !initial_seen.contains(c.id.as_str())
                            && !overflow.contains(c.id.as_str())
                            && !initial_keys.contains(&(
                                c.provider.as_str(),
                                c.model_id.as_str(),
                                c.option_signature.as_str(),
                            ))
                    })
                    .collect()
            };
            let webhook_url = file.config.catalog_drift_webhook_url.clone();
            if !newly_recorded.is_empty() || efforts_synced {
                if !newly_recorded.is_empty() {
                    let mut seen_queue: VecDeque<String> =
                        file.catalog_drift_seen_ids.drain(..).collect();
                    let mut seen_set: HashSet<String> = seen_queue.iter().cloned().collect();
                    for candidate in &newly_recorded {
                        make_catalog_room(
                            &mut file.catalog_drift,
                            &mut seen_queue,
                            &mut seen_set,
                            &mut overflow,
                        );
                        record_seen_id(&mut seen_queue, &mut seen_set, &mut overflow, &candidate.id);
                        file.catalog_drift.push(candidate.clone());
                    }
                    file.catalog_drift_seen_ids = seen_queue.into_iter().collect();
                }
                record_snapshot_digest(
                    &mut file.catalog_drift_snapshot_digests,
                    &snapshot_digest,
                );
                fit_catalog_drift_within_budget(&mut file, now_ms, &mut overflow);
                self.save_unlocked(&mut file, now_ms)?;
            }
            (newly_recorded, webhook_url)
        };

        let webhook_deadline = Instant::now() + webhook::MAX_OBSERVE_WEBHOOK_DEADLINE;
        for entry in &recorded {
            if let Some(bus) = events {
                bus.publish(entry.to_live_event());
            }
            self.notify_catalog_hook(entry, webhook_url.as_deref(), webhook_deadline);
        }
        Ok(recorded)
    }

    fn notify_catalog_hook(
        &self,
        entry: &CatalogDriftEntry,
        webhook_url: Option<&str>,
        webhook_deadline: Instant,
    ) {
        if let Some(hook) = self.catalog_hook() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                hook.notify(entry);
            }));
        }
        let default_transport = LoopbackIngestTransport;
        let transport = self.webhook_transport().unwrap_or(&default_transport);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            webhook::dispatch_configured_webhooks(
                self.state_dir(),
                webhook_url,
                entry,
                transport,
                webhook_deadline,
            );
        }));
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
