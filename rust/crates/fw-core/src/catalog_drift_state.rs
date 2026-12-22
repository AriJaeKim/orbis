//! Shared persisted contract and fail-closed validator for `<state_dir>/catalog_drift_state.json`.
//!
//! Used by both `fw-daemon` (`model_drift`) and `fw-core` (`direct_cli_runner::catalog_efforts`)
//! so catalog drift state stays strictly isolated from `model_drift_state.json` and
//! `connectors.json` (preserving 100% rollback compatibility) while enforcing identical
//! schema, size, uniqueness, and field validation across daemon and CLI readers.
#![forbid(unsafe_code)]

use crate::{
    direct_cli_runner::is_valid_effort_slug,
    json::{Limits, parse_strict},
    secrets::{has_url_credentials, looks_like_raw_secret},
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

/// Sidecar file name inside `<state_dir>` for persisted catalog drift state.
pub const CATALOG_DRIFT_FILE_NAME: &str = "catalog_drift_state.json";
/// Current persisted schema version for `catalog_drift_state.json`.
pub const CATALOG_DRIFT_SCHEMA_VERSION: u8 = 1;
/// Hard byte ceiling for `catalog_drift_state.json` (1 MiB).
pub const MAX_CATALOG_DRIFT_FILE_BYTES: usize = 1024 * 1024;
/// Maximum persisted catalog drift alert records retained in `catalog_drift_state.json`.
pub const MAX_CATALOG_DRIFT_ENTRIES: usize = 256;
/// Maximum persisted exact deduplication IDs retained before folding/overflow.
pub const MAX_CATALOG_DRIFT_SEEN_IDS: usize = 4096;
/// Maximum exact 8-byte entry IDs retained in the bounded overflow ring (16,384 * 16 = 256 KiB hex).
pub const MAX_CATALOG_DRIFT_OVERFLOW_IDS: usize = 16_384;
/// Maximum persisted catalog observation snapshot SHA-256 digests retained.
pub const MAX_CATALOG_DRIFT_SNAPSHOT_DIGESTS: usize = 64;
/// Length of a full SHA-256 snapshot digest (64 lowercase hex chars).
pub const SNAPSHOT_DIGEST_HEX_LEN: usize = 64;
/// Length of a full SHA-256 connector configuration fingerprint (64 lowercase hex chars).
pub const CONNECTOR_FINGERPRINT_HEX_LEN: usize = 64;
/// Length of the hex option-signature fingerprint (64 bits = 16 lowercase hex chars).
pub const OPTION_SIGNATURE_HEX_LEN: usize = 16;
/// Prefix of deterministic drift entry identifiers (`mcd-` + 16 lowercase hex chars).
pub const DRIFT_ID_PREFIX: &str = "mcd-";
/// Hex character length per packed overflow ID (8 bytes = 16 lowercase hex chars).
pub const OVERFLOW_ENTRY_HEX_LEN: usize = 16;
/// Maximum effort tokens tracked on a single drift record.
pub const MAX_DRIFT_EFFORTS: usize = 16;
/// Maximum option tokens tracked on a single drift record.
pub const MAX_DRIFT_OPTIONS: usize = 32;
/// Maximum length of an option token or actor identifier.
pub const MAX_OPTION_TOKEN_LEN: usize = 64;
/// Maximum length of a model identifier stored in catalog drift state.
pub const MAX_MODEL_ID_LEN: usize = 128;
/// Maximum webhook URL length accepted for catalog drift notifications.
pub const MAX_WEBHOOK_URL_BYTES: usize = 256;
/// Maximum number of connectors tracked in `connector_events`.
pub const MAX_CONNECTORS: usize = 32;
/// Maximum number of opted-in events per connector.
pub const MAX_CONNECTOR_EVENTS: usize = 32;
/// Maximum byte length of a connector event name.
pub const MAX_EVENT_NAME_BYTES: usize = 64;
/// Maximum byte length of a connector identifier.
pub const MAX_CONNECTOR_ID_BYTES: usize = 64;
/// Largest timestamp accepted from persisted state (year 9999, matching `model_drift::telemetry`).
pub const MAX_TIMESTAMP_MS: i64 = 253_402_300_799_999;

/// Validation / decoding error for `catalog_drift_state.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogDriftDecodeError {
    Oversized,
    InvalidJson,
    UnsupportedSchemaVersion,
    InvalidState,
}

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

/// Persisted, deduplicated catalog drift record stored in `catalog_drift_state.json`.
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

/// Identity-bound event opt-in for one connector stored in `catalog_drift_state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorEventOptIn {
    /// Lowercase hex SHA-256 fingerprint of the connector's persisted configuration.
    pub config_fingerprint: String,
    /// Opted-in event allowlist for this connector configuration.
    pub events: Vec<String>,
}

/// Whole persisted sidecar document stored in `<state_dir>/catalog_drift_state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogDriftFile {
    pub schema_version: u8,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub catalog_drift: Vec<CatalogDriftEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_drift_seen_ids: Vec<String>,
    /// Compact lowercase-hex packed sequence of unique 8-byte entry-ID suffixes
    /// (`16 * N` hex chars, `1 <= N <= MAX_CATALOG_DRIFT_OVERFLOW_IDS`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_drift_seen_overflow: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_drift_snapshot_digests: Vec<String>,
    /// Optional fail-safe loopback webhook URL for catalog drift notifications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_drift_webhook_url: Option<String>,
    /// Per-connector identity-bound event allowlists (`connector_id -> opt-in`),
    /// stored in the sidecar so `connectors.json` stays strictly rollback-compatible.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connector_events: BTreeMap<String, ConnectorEventOptIn>,
}

impl Default for CatalogDriftFile {
    fn default() -> Self {
        Self {
            schema_version: CATALOG_DRIFT_SCHEMA_VERSION,
            updated_at_ms: 0,
            catalog_drift: Vec::new(),
            catalog_drift_seen_ids: Vec::new(),
            catalog_drift_seen_overflow: None,
            catalog_drift_snapshot_digests: Vec::new(),
            catalog_drift_webhook_url: None,
            connector_events: BTreeMap::new(),
        }
    }
}

/// Whether `ms` is a usable non-negative UNIX millisecond timestamp.
#[must_use]
pub fn valid_timestamp_ms(ms: i64) -> bool {
    (0..=MAX_TIMESTAMP_MS).contains(&ms)
}

#[must_use]
fn is_lower_hex_byte(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

/// Parse 16 lowercase hex bytes into an 8-byte ID suffix.
#[must_use]
pub fn decode_hex_8(raw: &str) -> Option<[u8; 8]> {
    let bytes = raw.as_bytes();
    if bytes.len() != OVERFLOW_ENTRY_HEX_LEN {
        return None;
    }
    let mut out = [0u8; 8];
    for i in 0..8 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

/// Append `bytes` as 16 lowercase hex characters into `out`.
pub fn push_hex_8(out: &mut String, bytes: &[u8; 8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

/// Extract the 8-byte raw suffix from a valid `mcd-<16 hex>` entry ID.
#[must_use]
pub fn parse_entry_id_bytes(id: &str) -> Option<[u8; 8]> {
    id.strip_prefix(DRIFT_ID_PREFIX).and_then(decode_hex_8)
}

#[must_use]
pub fn is_valid_entry_id(id: &str) -> bool {
    parse_entry_id_bytes(id).is_some()
}

#[must_use]
pub fn is_valid_option_signature(sig: &str) -> bool {
    sig.len() == OPTION_SIGNATURE_HEX_LEN && sig.bytes().all(is_lower_hex_byte)
}

#[must_use]
pub fn is_valid_snapshot_digest(digest: &str) -> bool {
    digest.len() == SNAPSHOT_DIGEST_HEX_LEN && digest.bytes().all(is_lower_hex_byte)
}

#[must_use]
pub fn is_valid_connector_fingerprint(fingerprint: &str) -> bool {
    fingerprint.len() == CONNECTOR_FINGERPRINT_HEX_LEN
        && fingerprint.bytes().all(is_lower_hex_byte)
}

/// Compute a deterministic SHA-256 identity fingerprint over a connector's
/// persisted 11-field configuration (`connectors.json` base schema) so event
/// opt-ins in `catalog_drift_state.json` cannot transfer across endpoint or
/// configuration replacements reusing the same connector ID.
#[must_use]
pub fn connector_config_fingerprint(item: &serde_json::Value) -> Option<String> {
    let obj = item.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let provider_id = obj.get("providerId")?.as_str()?;
    let kind = obj.get("kind")?.as_str()?;
    let builtin = obj.get("builtin")?.as_bool()?;
    let label = obj.get("label")?.as_str()?;
    let enabled = obj.get("enabled")?.as_bool()?;
    let require_human_approval = obj.get("requireHumanApproval")?.as_bool()?;
    let redact_payloads = obj.get("redactPayloads")?.as_bool()?;
    let credential_env = obj.get("credentialEnv")?.as_str()?;
    let target = obj.get("target")?.as_str()?;
    let endpoint_url = obj.get("endpointUrl")?.as_str()?;

    let mut hasher = Sha256::new();
    hasher.update(b"orbis-connector-config-v1\0");
    for field in [
        id,
        provider_id,
        kind,
        label,
        credential_env,
        target,
        endpoint_url,
    ] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.update([
        u8::from(builtin),
        u8::from(enabled),
        u8::from(require_human_approval),
        u8::from(redact_payloads),
    ]);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(CONNECTOR_FINGERPRINT_HEX_LEN);
    for chunk in digest.as_chunks::<8>().0 {
        push_hex_8(&mut out, chunk);
    }
    Some(out)
}

/// Validate a compact hex-encoded bounded overflow ring (`1..=MAX_CATALOG_DRIFT_OVERFLOW_IDS`
/// unique 16-char lowercase hex entries).
#[must_use]
pub fn is_valid_seen_overflow_hex(raw: &str) -> bool {
    if raw.is_empty() || !raw.len().is_multiple_of(OVERFLOW_ENTRY_HEX_LEN) {
        return false;
    }
    let count = raw.len() / OVERFLOW_ENTRY_HEX_LEN;
    if count > MAX_CATALOG_DRIFT_OVERFLOW_IDS {
        return false;
    }
    let mut seen = HashSet::with_capacity(count);
    for chunk in raw.as_bytes().as_chunks::<OVERFLOW_ENTRY_HEX_LEN>().0 {
        let Ok(slice) = std::str::from_utf8(chunk) else {
            return false;
        };
        let Some(bytes) = decode_hex_8(slice) else {
            return false;
        };
        if !seen.insert(bytes) {
            return false;
        }
    }
    true
}

#[must_use]
pub fn is_valid_provider_token(provider: &str) -> bool {
    let bytes = provider.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !provider.contains("..")
}

#[must_use]
pub fn is_valid_model_id_syntax(model: &str) -> bool {
    let trimmed = model.trim();
    !trimmed.is_empty()
        && trimmed.len() == model.len()
        && trimmed.len() <= MAX_MODEL_ID_LEN
        && !trimmed
            .bytes()
            .any(|b| !b.is_ascii() || b.is_ascii_control() || b.is_ascii_whitespace())
        && !trimmed.contains("..")
        && !looks_like_raw_secret(trimmed, false)
}

#[must_use]
pub fn is_valid_option_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    (1..=MAX_OPTION_TOKEN_LEN).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        && !looks_like_raw_secret(token, false)
}

#[must_use]
pub fn is_valid_actor(actor: &str) -> bool {
    let trimmed = actor.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAX_OPTION_TOKEN_LEN
        && !trimmed.chars().any(char::is_control)
        && !looks_like_raw_secret(trimmed, false)
}

#[must_use]
pub fn is_valid_connector_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_CONNECTOR_ID_BYTES
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[must_use]
pub fn is_valid_connector_event_name(name: &str) -> bool {
    (1..=MAX_EVENT_NAME_BYTES).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && !name.contains("..")
        && !looks_like_raw_secret(name, true)
}

#[must_use]
pub fn is_valid_webhook_url_syntax(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() != raw.len()
        || trimmed.len() > MAX_WEBHOOK_URL_BYTES
        || trimmed.contains(['?', '#', '@', '\\'])
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || has_url_credentials(trimmed)
        || looks_like_raw_secret(trimmed, false)
    {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port_opt) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((v6, after_close)) = after_open.split_once(']') else {
            return false;
        };
        let port = if after_close.is_empty() {
            None
        } else {
            let Some(p) = after_close.strip_prefix(':') else {
                return false;
            };
            Some(p)
        };
        (v6, port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return false;
    }
    if let Some(p) = port_opt {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if p.parse::<u16>().ok().is_none_or(|port| port == 0) {
            return false;
        }
    }
    true
}

impl CatalogDriftEntry {
    pub fn validate(&self) -> Result<(), CatalogDriftDecodeError> {
        if !is_valid_entry_id(&self.id)
            || !is_valid_provider_token(&self.provider)
            || !is_valid_model_id_syntax(&self.model_id)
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
            return Err(CatalogDriftDecodeError::InvalidState);
        }
        Ok(())
    }
}

impl CatalogDriftFile {
    pub fn validate(&self) -> Result<(), CatalogDriftDecodeError> {
        if self.schema_version != CATALOG_DRIFT_SCHEMA_VERSION {
            return Err(CatalogDriftDecodeError::UnsupportedSchemaVersion);
        }
        if !valid_timestamp_ms(self.updated_at_ms)
            || self.catalog_drift.len() > MAX_CATALOG_DRIFT_ENTRIES
            || self.catalog_drift_seen_ids.len() > MAX_CATALOG_DRIFT_SEEN_IDS
            || self.catalog_drift_snapshot_digests.len() > MAX_CATALOG_DRIFT_SNAPSHOT_DIGESTS
            || self.connector_events.len() > MAX_CONNECTORS
        {
            return Err(CatalogDriftDecodeError::InvalidState);
        }
        let mut seen_ids = HashSet::with_capacity(self.catalog_drift.len());
        let mut seen_sigs = HashSet::with_capacity(self.catalog_drift.len());
        for entry in &self.catalog_drift {
            entry.validate()?;
            if !seen_ids.insert(entry.id.as_str())
                || !seen_sigs.insert((
                    entry.provider.as_str(),
                    entry.model_id.as_str(),
                    entry.option_signature.as_str(),
                ))
            {
                return Err(CatalogDriftDecodeError::InvalidState);
            }
        }
        let mut dedup_seen = HashSet::with_capacity(self.catalog_drift_seen_ids.len());
        for id in &self.catalog_drift_seen_ids {
            if !is_valid_entry_id(id) || !dedup_seen.insert(id.as_str()) {
                return Err(CatalogDriftDecodeError::InvalidState);
            }
        }
        if let Some(ref overflow) = self.catalog_drift_seen_overflow
            && !is_valid_seen_overflow_hex(overflow)
        {
            return Err(CatalogDriftDecodeError::InvalidState);
        }
        let mut snap_seen = HashSet::with_capacity(self.catalog_drift_snapshot_digests.len());
        for digest in &self.catalog_drift_snapshot_digests {
            if !is_valid_snapshot_digest(digest) || !snap_seen.insert(digest.as_str()) {
                return Err(CatalogDriftDecodeError::InvalidState);
            }
        }
        if let Some(ref url) = self.catalog_drift_webhook_url
            && !is_valid_webhook_url_syntax(url)
        {
            return Err(CatalogDriftDecodeError::InvalidState);
        }
        for (connector_id, opt_in) in &self.connector_events {
            if !is_valid_connector_id(connector_id)
                || !is_valid_connector_fingerprint(&opt_in.config_fingerprint)
                || opt_in.events.len() > MAX_CONNECTOR_EVENTS
            {
                return Err(CatalogDriftDecodeError::InvalidState);
            }
            let mut ev_seen = HashSet::with_capacity(opt_in.events.len());
            for ev in &opt_in.events {
                if !is_valid_connector_event_name(ev) || !ev_seen.insert(ev.as_str()) {
                    return Err(CatalogDriftDecodeError::InvalidState);
                }
            }
        }
        Ok(())
    }
}

/// Strictly parse and validate persisted bytes of `catalog_drift_state.json`.
pub fn parse_catalog_drift_file(bytes: &[u8]) -> Result<CatalogDriftFile, CatalogDriftDecodeError> {
    if bytes.len() > MAX_CATALOG_DRIFT_FILE_BYTES {
        return Err(CatalogDriftDecodeError::Oversized);
    }
    let limits = Limits {
        max_bytes: MAX_CATALOG_DRIFT_FILE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(bytes, limits).map_err(|_| CatalogDriftDecodeError::InvalidJson)?;
    if !value.is_object() {
        return Err(CatalogDriftDecodeError::InvalidJson);
    }
    let file: CatalogDriftFile =
        serde_json::from_value(value).map_err(|_| CatalogDriftDecodeError::InvalidState)?;
    file.validate()?;
    Ok(file)
}
