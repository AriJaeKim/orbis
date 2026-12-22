//! On-disk live catalog effort lookup wired into [`super::build_request`] and
//! [`super::build_claude_resume_request`].
//!
//! Only runs when a caller requests a valid non-legacy effort slug outside the
//! static family baseline, reading local T3 provider caches, Codex's
//! `models_cache.json`, and Orbis's daemon catalog-drift sidecar / scoped
//! custom-provider catalogs fail-closed with bounded, no-symlink reads.

use super::{
    Provider,
    efforts::{effort_allowed_for_model, is_valid_effort_slug, legacy_effort_cap},
};
use crate::{
    catalog_drift_state::{
        CATALOG_DRIFT_FILE_NAME, MAX_CATALOG_DRIFT_FILE_BYTES, parse_catalog_drift_file,
    },
    custom_providers_state::{
        CUSTOM_PROVIDERS_FILE_NAME, CustomProviderKind, MAX_CUSTOM_PROVIDERS_FILE_BYTES,
        parse_custom_providers_document,
    },
    json::{Limits, parse_strict},
    skill_dir::{DAEMON_STATE_SUBDIR, HOME_ENV, resolve_default_skill_dir},
    storage::VerifiedDir,
    t3_instances::{
        default_provider_instance_ids, is_valid_t3_cache_instance_id, load_provider_instance_ids,
        resolve_codex_api_instance_id, resolve_provider_instance_id, t3_cache_ready,
        t3_cache_record_matches_instance,
    },
};
use chrono::{DateTime, FixedOffset};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

/// Upper bound on local T3/Codex provider catalog caches read for effort discovery (4 MiB).
const MAX_CATALOG_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on `catalog_drift_state.json` (1 MiB, shared with `fw_core::catalog_drift_state`).
#[cfg(test)]
const MAX_DRIFT_FILE_BYTES: usize = MAX_CATALOG_DRIFT_FILE_BYTES;
/// Upper bound on discovered effort slugs returned for a single model.
const MAX_DISCOVERED_EFFORTS: usize = 32;

fn read_bytes_bounded(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())?;
    let dir = VerifiedDir::strict(parent).ok()?;
    dir.bounded_read(file_name, max_bytes).ok()
}

fn read_json_bounded(path: &Path, max_bytes: usize) -> Option<Value> {
    let bytes = read_bytes_bounded(path, max_bytes)?;
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    parse_strict(&bytes, limits).ok()
}

fn insert_valid_effort(efforts: &mut BTreeSet<String>, raw: &str) {
    if efforts.len() >= MAX_DISCOVERED_EFFORTS {
        return;
    }
    let lower = raw.trim().to_ascii_lowercase();
    if is_valid_effort_slug(&lower) {
        efforts.insert(lower);
    }
}

/// A validated, authoritative live catalog snapshot.
///
/// `model_efforts == None` distinguishes authoritative absence (the model was
/// withdrawn from a valid newer snapshot) from an unavailable or unreadable
/// cache (`Option<LiveCacheSnapshot> == None`), preventing older caches or
/// historical drift records from resurrecting withdrawn models.
struct LiveCacheSnapshot {
    timestamp: Option<DateTime<FixedOffset>>,
    model_efforts: Option<BTreeSet<String>>,
}

fn read_t3_cache_snapshot(
    path: &Path,
    expected_instance_id: &str,
    target_id: &str,
) -> Option<LiveCacheSnapshot> {
    if !is_valid_t3_cache_instance_id(expected_instance_id) {
        return None;
    }
    let record = read_json_bounded(path, MAX_CATALOG_FILE_BYTES)?;
    if !t3_cache_ready(&record) || !t3_cache_record_matches_instance(&record, expected_instance_id)
    {
        return None;
    }
    let models = record["models"].as_array()?;
    let checked_at = record["checkedAt"]
        .as_str()
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok());
    let mut found = false;
    let mut efforts = BTreeSet::new();
    for model in models {
        let Some(slug) = model["slug"].as_str() else {
            continue;
        };
        if slug != target_id {
            continue;
        }
        found = true;
        for desc in model
            .pointer("/capabilities/optionDescriptors")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if !matches!(
                desc["id"].as_str(),
                Some("effort" | "reasoningEffort" | "thought_level")
            ) {
                continue;
            }
            for opt in desc["options"].as_array().into_iter().flatten() {
                if let Some(id) = opt["id"].as_str() {
                    insert_valid_effort(&mut efforts, id);
                }
            }
        }
    }
    Some(LiveCacheSnapshot {
        timestamp: checked_at,
        model_efforts: found.then_some(efforts),
    })
}

fn read_codex_cache_snapshot(path: &Path, target_id: &str) -> Option<LiveCacheSnapshot> {
    let doc = read_json_bounded(path, MAX_CATALOG_FILE_BYTES)?;
    let models = doc["models"].as_array()?;
    let fetched_at = doc["fetched_at"]
        .as_str()
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok());
    let mut found = false;
    let mut efforts = BTreeSet::new();
    for model in models {
        if model["visibility"] != "list" {
            continue;
        }
        let Some(slug) = model["slug"].as_str() else {
            continue;
        };
        if slug != target_id {
            continue;
        }
        found = true;
        for level in model["supported_reasoning_levels"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(effort) = level["effort"].as_str() {
                insert_valid_effort(&mut efforts, effort);
            }
        }
    }
    Some(LiveCacheSnapshot {
        timestamp: fetched_at,
        model_efforts: found.then_some(efforts),
    })
}

fn drift_provider_matches(provider: Provider, raw: &str) -> bool {
    match provider {
        Provider::Claude => matches!(raw, "claudeAgent" | "claude" | "anthropic"),
        Provider::Codex => matches!(raw, "codex" | "codex_api" | "codex_2" | "openai"),
        Provider::Agy => matches!(raw, "antigravity" | "agy" | "gemini"),
        Provider::Bonsai => raw == "bonsai",
    }
}

fn model_provider_prefix(model: &str) -> Option<String> {
    let trimmed = model.trim();
    let (prefix, rest) = trimmed.split_once('/')?;
    if prefix.is_empty() || rest.is_empty() {
        return None;
    }
    Some(prefix.to_ascii_lowercase())
}

fn collect_drift_state_efforts(
    path: &Path,
    provider: Provider,
    model_prefix: Option<&str>,
    target_id: &str,
    out: &mut BTreeSet<String>,
) -> bool {
    let Some(bytes) = read_bytes_bounded(path, MAX_CATALOG_DRIFT_FILE_BYTES) else {
        return false;
    };
    let Ok(doc) = parse_catalog_drift_file(&bytes) else {
        return false;
    };
    let latest = doc
        .catalog_drift
        .iter()
        .filter(|entry| {
            let scoped = match model_prefix {
                Some(prefix) => entry.provider.eq_ignore_ascii_case(prefix),
                None if provider == Provider::Codex => entry.provider == "codex",
                None => drift_provider_matches(provider, &entry.provider),
            };
            scoped && entry.model_id == target_id
        })
        .max_by_key(|entry| entry.detected_at_ms);
    if let Some(entry) = latest {
        for slug in &entry.observed_efforts {
            insert_valid_effort(out, slug);
        }
    }
    latest.is_some()
}

fn custom_provider_kind_matches(provider: Provider, kind: CustomProviderKind) -> bool {
    match provider {
        Provider::Claude => kind == CustomProviderKind::AnthropicCompatible,
        Provider::Codex => matches!(
            kind,
            CustomProviderKind::OpenaiCompatible
                | CustomProviderKind::Openrouter
                | CustomProviderKind::Groq
                | CustomProviderKind::Deepseek
        ),
        Provider::Agy => kind == CustomProviderKind::CustomCli,
        Provider::Bonsai => matches!(
            kind,
            CustomProviderKind::Ollama
                | CustomProviderKind::Llamacpp
                | CustomProviderKind::OpenaiCompatible
        ),
    }
}

fn custom_provider_record_scoped(
    provider: Provider,
    model_prefix: Option<&str>,
    record_id: &str,
) -> bool {
    if let Some(prefix) = model_prefix {
        return record_id.eq_ignore_ascii_case(prefix);
    }
    // Unqualified native provider slugs (`claude-opus-5-6`, `gpt-6.4-nova`,
    // `gemini-5-neon`) must never inherit efforts from unrelated custom
    // providers; only local Bonsai runtimes or explicitly matching native IDs
    // qualify without a `<provider_id>/` prefix.
    match provider {
        Provider::Bonsai => true,
        Provider::Codex => record_id == "codex",
        _ => drift_provider_matches(provider, record_id),
    }
}

enum CustomScope {
    MissingCatalog,
    Unlisted,
    Owned,
}

fn collect_custom_provider_efforts(
    state_dir: &Path,
    provider: Provider,
    model_prefix: Option<&str>,
    target_id: &str,
    out: &mut BTreeSet<String>,
) -> io::Result<CustomScope> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid custom provider catalog",
        )
    };
    let bytes = match VerifiedDir::strict(state_dir).and_then(|dir| {
        dir.bounded_read(CUSTOM_PROVIDERS_FILE_NAME, MAX_CUSTOM_PROVIDERS_FILE_BYTES)
    }) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(CustomScope::MissingCatalog);
        }
        Err(_) => return Err(invalid()),
    };
    let doc = parse_custom_providers_document(&bytes).map_err(|_| invalid())?;
    let mut found = false;
    for record in &doc.providers {
        if !custom_provider_kind_matches(provider, record.kind)
            || !custom_provider_record_scoped(provider, model_prefix, &record.id)
        {
            continue;
        }
        found = true;
        for model in &record.ingested_models {
            if model.id != target_id {
                continue;
            }
            for slug in &model.effort_levels {
                insert_valid_effort(out, slug);
            }
        }
    }
    Ok(if found {
        CustomScope::Owned
    } else {
        CustomScope::Unlisted
    })
}

/// Select the authoritative valid live catalog snapshot by timestamp BEFORE
/// looking up the target model so a newer snapshot that omits a withdrawn model
/// is never overridden by an older snapshot.
fn select_authoritative_live_cache(
    t3_snapshot: Option<LiveCacheSnapshot>,
    codex_snapshot: Option<LiveCacheSnapshot>,
) -> Option<LiveCacheSnapshot> {
    match (t3_snapshot, codex_snapshot) {
        // Align equal-timestamp tie-break (`codex_ts > t3_ts`) with
        // `fw_daemon::model_catalog_routes` (prefer T3 cache on equal timestamps).
        (Some(t3), Some(codex)) => match (t3.timestamp, codex.timestamp) {
            (Some(t3_ts), Some(codex_ts)) => {
                if codex_ts > t3_ts {
                    Some(codex)
                } else {
                    Some(t3)
                }
            }
            // Prefer timestamped cache over untimestamped cache.
            (Some(_), None) => Some(t3),
            (None, Some(_)) => Some(codex),
            // Both untimestamped: prefer T3 over untimestamped Codex.
            (None, None) => Some(t3),
        },
        (Some(t3), None) => Some(t3),
        (None, Some(codex)) => Some(codex),
        (None, None) => None,
    }
}

fn read_provider_t3_snapshot(
    provider: Provider,
    model_prefix: Option<&str>,
    target_id: &str,
    skill_dir: Option<&Path>,
    home: Option<&Path>,
    env_lookup: &impl Fn(&str) -> Option<OsString>,
) -> io::Result<Option<LiveCacheSnapshot>> {
    if provider == Provider::Bonsai {
        return Ok(None);
    }
    let instances = match skill_dir {
        Some(dir) => load_provider_instance_ids(dir)?,
        None => default_provider_instance_ids(),
    };
    let cache_id = match provider {
        Provider::Claude => resolve_provider_instance_id(&instances, "claude"),
        Provider::Codex if matches!(model_prefix, Some("codex_api" | "codex_2")) => {
            let Some(id) = resolve_codex_api_instance_id(&instances) else {
                return Ok(None);
            };
            id
        }
        Provider::Codex => resolve_provider_instance_id(&instances, "codex"),
        Provider::Agy => resolve_provider_instance_id(&instances, "gemini"),
        Provider::Bonsai => return Ok(None),
    };
    if !is_valid_t3_cache_instance_id(cache_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid t3 cache instance id",
        ));
    }
    let Some(t3_home) = env_lookup("T3CODE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".t3")))
    else {
        return Ok(None);
    };
    Ok(read_t3_cache_snapshot(
        &t3_home.join("caches").join(format!("{cache_id}.json")),
        cache_id,
        target_id,
    ))
}

fn resolve_home(env_lookup: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    env_lookup(HOME_ENV)
        .or_else(|| env_lookup("HOME"))
        .or_else(|| env_lookup("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Resolve live-discovered effort slugs for `(provider, model)` from on-disk
/// provider discovery caches and validated daemon catalog-drift state.
///
/// Zero filesystem I/O occurs when `effort` is `None`, invalid, blocked by a
/// legacy model cap, or already covered by the static family baseline.
pub(super) fn discover_catalog_efforts(
    provider: Provider,
    model: &str,
    effort: Option<&str>,
    env_lookup: &impl Fn(&str) -> Option<OsString>,
) -> Vec<String> {
    let Some(level) = effort else {
        return Vec::new();
    };
    if !is_valid_effort_slug(level)
        || legacy_effort_cap(model).is_some()
        || effort_allowed_for_model(model, level)
    {
        return Vec::new();
    }

    // Catalog IDs are opaque. Only the routing prefix is outside the model ID.
    // A custom prefix is checked against the provider record or drift entry below.
    let model = model.trim();
    let model_prefix = model_provider_prefix(model);
    let scoped_id = model.split_once('/').map_or(model, |(_, id)| id);
    let home = resolve_home(env_lookup);
    let skill_dir = resolve_default_skill_dir(env_lookup, Path::is_dir);
    let mut found = BTreeSet::new();

    let state_dir = skill_dir.as_ref().map(|dir| dir.join(DAEMON_STATE_SUBDIR));
    let custom_scope = model_prefix
        .as_deref()
        .is_some_and(|id| !drift_provider_matches(provider, id));
    // Resolve a possible custom provider first. If no record owns this prefix,
    // a native cache can match only the complete namespaced slug.
    if custom_scope && let Some(dir) = &state_dir {
        match collect_custom_provider_efforts(
            dir,
            provider,
            model_prefix.as_deref(),
            scoped_id,
            &mut found,
        ) {
            Err(_) => return Vec::new(),
            Ok(CustomScope::Owned) => return found.into_iter().collect(),
            // Only a missing catalog permits custom history. A deleted provider
            // in a present catalog must not be resurrected.
            Ok(CustomScope::MissingCatalog)
                if collect_drift_state_efforts(
                    &dir.join(CATALOG_DRIFT_FILE_NAME),
                    provider,
                    model_prefix.as_deref(),
                    scoped_id,
                    &mut found,
                ) =>
            {
                return found.into_iter().collect();
            }
            _ => {}
        }
    }
    let native_prefix = model_prefix.as_deref().filter(|_| !custom_scope);
    let target_id = if custom_scope { model } else { scoped_id };
    let Ok(t3_snapshot) = read_provider_t3_snapshot(
        provider,
        native_prefix,
        target_id,
        skill_dir.as_deref(),
        home.as_deref(),
        env_lookup,
    ) else {
        return Vec::new();
    };
    let codex_snapshot = if provider == Provider::Codex
        && !matches!(native_prefix, Some("codex_api" | "codex_2"))
    {
        let codex_home = env_lookup("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".codex")));
        codex_home
            .and_then(|root| read_codex_cache_snapshot(&root.join("models_cache.json"), target_id))
    } else {
        None
    };

    if let Some(authoritative) = select_authoritative_live_cache(t3_snapshot, codex_snapshot) {
        return authoritative
            .model_efforts
            .unwrap_or_default()
            .into_iter()
            .collect();
    }

    if let Some(dir) = state_dir {
        if !custom_scope
            && matches!(
                collect_custom_provider_efforts(
                    &dir,
                    provider,
                    native_prefix,
                    target_id,
                    &mut found
                ),
                Ok(CustomScope::Owned) | Err(_)
            )
        {
            return found.into_iter().collect();
        }
        collect_drift_state_efforts(
            &dir.join(CATALOG_DRIFT_FILE_NAME),
            provider,
            native_prefix,
            target_id,
            &mut found,
        );
    }

    found.into_iter().collect()
}

#[cfg(test)]
#[path = "catalog_efforts_tests.rs"]
mod tests;
