//! Shared T3 Code provider instance resolution and cache record validation.
//!
//! Used by both `fw-daemon` (`t3_quota`, `model_catalog_routes`) and `fw-core`
//! (`direct_cli_runner::catalog_efforts`) so configured alternate T3 instance
//! IDs and `instanceId` ownership checks stay identical across daemon and CLI.
#![forbid(unsafe_code)]

use crate::{
    json::{Limits, parse_strict},
    providers, secrets,
    storage::VerifiedDir,
};
use serde_json::Value;
use std::{collections::BTreeMap, io, path::Path};

/// Top-level `config.json` key for overriding T3 provider instance IDs.
pub const T3_PROVIDER_INSTANCE_IDS_KEY: &str = "t3_provider_instance_ids";
/// Default T3 `providerInstanceId` for Claude.
pub const DEFAULT_CLAUDE_PROVIDER_INSTANCE_ID: &str = "claudeAgent";
/// Default T3 `providerInstanceId` for Codex.
pub const DEFAULT_CODEX_PROVIDER_INSTANCE_ID: &str = "codex";
/// Default T3 `providerInstanceId` for Gemini / Antigravity.
pub const DEFAULT_GEMINI_PROVIDER_INSTANCE_ID: &str = "antigravity";

const CONFIG_FILE: &str = "config.json";
const PROVIDERS: [&str; 3] = ["claude", "codex", "gemini"];
/// Maximum length of a T3 `providerInstanceId` configured in `config.json`.
pub const MAX_PROVIDER_INSTANCE_ID_LEN: usize = 128;

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Build the default provider -> T3 `providerInstanceId` mapping.
#[must_use]
pub fn default_provider_instance_ids() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert(
        "claude".to_owned(),
        DEFAULT_CLAUDE_PROVIDER_INSTANCE_ID.to_owned(),
    );
    map.insert(
        "codex".to_owned(),
        DEFAULT_CODEX_PROVIDER_INSTANCE_ID.to_owned(),
    );
    map.insert(
        "gemini".to_owned(),
        DEFAULT_GEMINI_PROVIDER_INSTANCE_ID.to_owned(),
    );
    map
}

/// Parse optional `t3_provider_instance_ids` (under `t3_quota_source.provider_instances`,
/// `daemon_http.t3_provider_instance_ids`, or top-level `t3_provider_instance_ids`)
/// from a parsed `config.json` document. Invalid shapes or values fail closed.
pub fn parse_provider_instance_ids(config: &Value) -> io::Result<BTreeMap<String, String>> {
    if !config.is_object() {
        return Err(invalid("config.json must be a JSON object"));
    }
    for section in ["t3_quota_source", "daemon_http"] {
        if config.get(section).is_some_and(|v| !v.is_null() && !v.is_object()) {
            return Err(invalid("invalid provider configuration section"));
        }
    }
    let mut out = default_provider_instance_ids();
    let sources = [
        config
            .get("t3_quota_source")
            .and_then(|section| section.get("provider_instances")),
        config
            .get("daemon_http")
            .and_then(|section| section.get(T3_PROVIDER_INSTANCE_IDS_KEY)),
        config.get(T3_PROVIDER_INSTANCE_IDS_KEY),
    ];
    for source in sources.into_iter().flatten() {
        if source.is_null() {
            continue;
        }
        apply_provider_instance_ids(&mut out, source)?;
    }
    Ok(out)
}

fn apply_provider_instance_ids(
    target: &mut BTreeMap<String, String>,
    value: &Value,
) -> io::Result<()> {
    let Some(map) = value.as_object() else {
        return Err(invalid("t3_provider_instance_ids must be a JSON object"));
    };
    for (raw_key, raw_val) in map {
        let key = raw_key.trim().to_ascii_lowercase();
        if key != providers::CODEX_API && !PROVIDERS.contains(&key.as_str()) {
            return Err(invalid(
                "t3_provider_instance_ids keys must be one of claude, codex, codex_api, gemini",
            ));
        }
        let Some(val) = raw_val.as_str() else {
            return Err(invalid(
                "t3_provider_instance_ids values must be non-empty strings",
            ));
        };
        let trimmed = val.trim();
        if !is_valid_t3_cache_instance_id(trimmed)
            || trimmed.len() > MAX_PROVIDER_INSTANCE_ID_LEN
            || trimmed.chars().any(char::is_control)
            || secrets::looks_like_raw_secret(trimmed, false)
        {
            return Err(invalid(
                "t3_provider_instance_ids values must be safe non-empty identifiers",
            ));
        }
        target.insert(key, trimmed.to_owned());
    }
    Ok(())
}

/// Load configured T3 provider instance IDs from `<skill_dir>/config.json` using
/// strict no-symlink/no-reparse directory verification.
///
/// Missing `skill_dir` or missing `config.json` falls back to built-in defaults.
/// A redirected/symlinked `skill_dir`/`config.json`, malformed JSON, or invalid
/// `t3_provider_instance_ids` fails closed with an error.
pub fn load_provider_instance_ids(skill_dir: &Path) -> io::Result<BTreeMap<String, String>> {
    let dir = match VerifiedDir::strict(skill_dir) {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(default_provider_instance_ids());
        }
        Err(err) => return Err(err),
    };
    let limits = Limits::default();
    let bytes = match dir.bounded_read(CONFIG_FILE, limits.max_bytes) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(default_provider_instance_ids());
        }
        Err(err) => return Err(err),
    };
    let config = parse_strict(&bytes, limits)
        .map_err(|_| invalid("config.json is malformed"))?;
    parse_provider_instance_ids(&config)
}

/// Return the configured T3 `providerInstanceId` for `provider`, falling back to
/// the built-in default when absent from `map`.
#[must_use]
pub fn resolve_provider_instance_id<'a>(
    map: &'a BTreeMap<String, String>,
    provider: &str,
) -> &'a str {
    if let Some(id) = map.get(provider) {
        return id.as_str();
    }
    match provider {
        "claude" => DEFAULT_CLAUDE_PROVIDER_INSTANCE_ID,
        "codex" => DEFAULT_CODEX_PROVIDER_INSTANCE_ID,
        providers::CODEX_API => providers::CODEX_API_T3,
        "gemini" => DEFAULT_GEMINI_PROVIDER_INSTANCE_ID,
        _ => "",
    }
}

/// Return the validated `codex_api` T3 instance ID if it does not collide with
/// reserved or subscription provider instance IDs.
#[must_use]
pub fn resolve_codex_api_instance_id(map: &BTreeMap<String, String>) -> Option<&str> {
    let id = resolve_provider_instance_id(map, providers::CODEX_API);
    let reserved = [
        "auto",
        "codex",
        "claude",
        "gemini",
        "antigravity",
        "bonsai",
        "ollama",
    ];
    if id.is_empty()
        || reserved.iter().any(|name| name.eq_ignore_ascii_case(id))
        || PROVIDERS
            .iter()
            .any(|p| resolve_provider_instance_id(map, p).eq_ignore_ascii_case(id))
    {
        return None;
    }
    Some(id)
}

/// Verify that a T3 cache instance ID is safe to join into `<T3CODE_HOME>/caches/<id>.json`.
#[must_use]
pub fn is_valid_t3_cache_instance_id(cache_id: &str) -> bool {
    !cache_id.is_empty() && !cache_id.contains(['/', '\\', ':'])
}

/// Verify that a parsed T3 provider cache record belongs to `expected_instance_id`
/// (matching daemon discovery: absent `instanceId` is allowed for legacy fixtures,
/// while any present `instanceId` must equal `expected_instance_id`).
#[must_use]
pub fn t3_cache_record_matches_instance(record: &Value, expected_instance_id: &str) -> bool {
    is_valid_t3_cache_instance_id(expected_instance_id)
        && record
            .get("instanceId")
            .is_none_or(|id| id.as_str() == Some(expected_instance_id))
}

/// Whether a T3 provider cache record represents a ready, authenticated provider.
#[must_use]
pub fn t3_cache_ready(record: &Value) -> bool {
    record["enabled"] == true
        && record["installed"] == true
        && record["status"] == "ready"
        && record.pointer("/auth/status").and_then(Value::as_str) != Some("unauthenticated")
}
