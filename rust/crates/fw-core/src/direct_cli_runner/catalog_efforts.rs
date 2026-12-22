//! On-disk live catalog effort lookup wired into [`super::build_request`] and
//! [`super::build_claude_resume_request`].
//!
//! Only runs when a caller requests a valid non-legacy effort slug outside the
//! static family baseline, reading local T3 provider caches, Codex's
//! `models_cache.json`, and Orbis's daemon drift/custom-provider catalogs
//! fail-closed with bounded, no-symlink reads.

use super::{
    Provider,
    efforts::{
        effort_allowed_for_model, is_valid_effort_slug, legacy_effort_cap, normalized_model_base,
    },
};
use crate::{
    json::{Limits, parse_strict},
    skill_dir::{DAEMON_STATE_SUBDIR, HOME_ENV, resolve_default_skill_dir},
    storage::VerifiedDir,
};
use chrono::{DateTime, FixedOffset};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Upper bound on local T3/Codex provider catalog caches read for effort discovery (4 MiB).
const MAX_CATALOG_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on `model_drift_state.json` (1 MiB, matching `fw_daemon::model_drift::store::MAX_DRIFT_FILE_BYTES`).
const MAX_DRIFT_FILE_BYTES: usize = 1024 * 1024;
/// Upper bound on `custom-providers.json` (1 MiB, matching `fw_daemon::provider_ingest::MAX_CUSTOM_PROVIDERS_FILE_BYTES`).
const MAX_CUSTOM_PROVIDERS_FILE_BYTES: usize = 1024 * 1024;
/// Upper bound on discovered effort slugs returned for a single model.
const MAX_DISCOVERED_EFFORTS: usize = 32;

fn read_json_bounded(path: &Path, max_bytes: usize) -> Option<Value> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())?;
    let dir = VerifiedDir::strict(parent).ok()?;
    let bytes = dir.bounded_read(file_name, max_bytes).ok()?;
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

fn t3_cache_ready(record: &Value) -> bool {
    record["enabled"] == true
        && record["installed"] == true
        && record["status"] == "ready"
        && record.pointer("/auth/status").and_then(Value::as_str) != Some("unauthenticated")
}

type LiveCacheEntry = (Option<DateTime<FixedOffset>>, BTreeSet<String>);

fn collect_t3_cache_efforts(path: &Path, target_base: &str) -> Option<LiveCacheEntry> {
    let record = read_json_bounded(path, MAX_CATALOG_FILE_BYTES)?;
    if !t3_cache_ready(&record) {
        return None;
    }
    let checked_at = record["checkedAt"]
        .as_str()
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok());
    let mut found = false;
    let mut efforts = BTreeSet::new();
    for model in record["models"].as_array().into_iter().flatten() {
        let Some(slug) = model["slug"].as_str() else {
            continue;
        };
        if normalized_model_base(slug) != target_base {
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
    found.then_some((checked_at, efforts))
}

fn collect_codex_cache_efforts(path: &Path, target_base: &str) -> Option<LiveCacheEntry> {
    let doc = read_json_bounded(path, MAX_CATALOG_FILE_BYTES)?;
    let fetched_at = doc["fetched_at"]
        .as_str()
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok());
    let mut found = false;
    let mut efforts = BTreeSet::new();
    for model in doc["models"].as_array().into_iter().flatten() {
        if model["visibility"] != "list" {
            continue;
        }
        let Some(slug) = model["slug"].as_str() else {
            continue;
        };
        if normalized_model_base(slug) != target_base {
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
    found.then_some((fetched_at, efforts))
}

fn drift_provider_matches(provider: Provider, raw: &str) -> bool {
    match provider {
        Provider::Claude => matches!(raw, "claudeAgent" | "claude" | "anthropic"),
        Provider::Codex => matches!(raw, "codex" | "codex_api" | "codex_2" | "openai"),
        Provider::Agy => matches!(raw, "antigravity" | "agy" | "gemini"),
        Provider::Bonsai => raw == "bonsai",
    }
}

fn collect_drift_state_efforts(
    path: &Path,
    provider: Provider,
    target_base: &str,
    out: &mut BTreeSet<String>,
) {
    let Some(doc) = read_json_bounded(path, MAX_DRIFT_FILE_BYTES) else {
        return;
    };
    // Keep only the latest drift entry per matching provider so withdrawn
    // efforts in older historical alerts are never resurrected.
    let mut latest_by_provider: HashMap<&str, ((i64, usize), &Value)> = HashMap::new();
    for (idx, entry) in doc["catalog_drift"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let Some(entry_provider) = entry["provider"].as_str() else {
            continue;
        };
        let Some(model_id) = entry["model_id"].as_str() else {
            continue;
        };
        if !drift_provider_matches(provider, entry_provider)
            || normalized_model_base(model_id) != target_base
        {
            continue;
        }
        let rank = (entry["detected_at_ms"].as_i64().unwrap_or(0), idx);
        match latest_by_provider.get(entry_provider) {
            Some((prev_rank, _)) if *prev_rank > rank => {}
            _ => {
                latest_by_provider.insert(entry_provider, (rank, entry));
            }
        }
    }
    for (_, entry) in latest_by_provider.into_values() {
        for effort in entry["observed_efforts"].as_array().into_iter().flatten() {
            if let Some(slug) = effort.as_str() {
                insert_valid_effort(out, slug);
            }
        }
    }
}

fn custom_provider_kind_matches(provider: Provider, kind: &str) -> bool {
    match provider {
        Provider::Claude => kind == "anthropic_compatible",
        Provider::Codex => matches!(
            kind,
            "openai_compatible" | "openrouter" | "groq" | "deepseek"
        ),
        Provider::Agy => kind == "custom_cli",
        Provider::Bonsai => matches!(kind, "ollama" | "llamacpp" | "openai_compatible"),
    }
}

fn collect_custom_provider_efforts(
    path: &Path,
    provider: Provider,
    target_base: &str,
    out: &mut BTreeSet<String>,
) -> bool {
    let Some(doc) = read_json_bounded(path, MAX_CUSTOM_PROVIDERS_FILE_BYTES) else {
        return false;
    };
    let mut found = false;
    for record in doc["providers"].as_array().into_iter().flatten() {
        let Some(kind) = record["kind"].as_str() else {
            continue;
        };
        if !custom_provider_kind_matches(provider, kind) {
            continue;
        }
        for model in record["ingested_models"].as_array().into_iter().flatten() {
            let Some(model_id) = model["id"].as_str() else {
                continue;
            };
            if normalized_model_base(model_id) != target_base {
                continue;
            }
            found = true;
            for effort in model["effort_levels"].as_array().into_iter().flatten() {
                if let Some(slug) = effort.as_str() {
                    insert_valid_effort(out, slug);
                }
            }
        }
    }
    found
}

fn resolve_home(env_lookup: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    env_lookup(HOME_ENV)
        .or_else(|| env_lookup("HOME"))
        .or_else(|| env_lookup("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Resolve live-discovered effort slugs for `(provider, model)` from on-disk
/// provider discovery caches and daemon state.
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

    let target_base = normalized_model_base(model);
    let home = resolve_home(env_lookup);
    let mut found = BTreeSet::new();
    let mut found_in_live_cache = false;

    let t3_entry = match provider {
        Provider::Claude => Some("claudeAgent"),
        Provider::Codex => Some("codex"),
        Provider::Agy => Some("antigravity"),
        Provider::Bonsai => None,
    }
    .and_then(|cache_name| {
        let t3_home = env_lookup("T3CODE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".t3")))?;
        collect_t3_cache_efforts(
            &t3_home.join("caches").join(format!("{cache_name}.json")),
            &target_base,
        )
    });

    let codex_entry = if provider == Provider::Codex {
        let codex_home = env_lookup("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".codex")));
        codex_home.and_then(|root| {
            collect_codex_cache_efforts(&root.join("models_cache.json"), &target_base)
        })
    } else {
        None
    };

    match (t3_entry, codex_entry) {
        (Some((Some(t3_ts), t3_efforts)), Some((Some(codex_ts), codex_efforts))) => {
            found_in_live_cache = true;
            let freshest = if codex_ts >= t3_ts {
                codex_efforts
            } else {
                t3_efforts
            };
            for slug in freshest {
                insert_valid_effort(&mut found, &slug);
            }
        }
        (t3_opt, codex_opt) => {
            if let Some((_, efforts)) = t3_opt {
                found_in_live_cache = true;
                for slug in efforts {
                    insert_valid_effort(&mut found, &slug);
                }
            }
            if let Some((_, efforts)) = codex_opt {
                found_in_live_cache = true;
                for slug in efforts {
                    insert_valid_effort(&mut found, &slug);
                }
            }
        }
    }

    if let Some(state_dir) = resolve_default_skill_dir(env_lookup, Path::is_dir)
        .map(|dir| dir.join(DAEMON_STATE_SUBDIR))
    {
        if collect_custom_provider_efforts(
            &state_dir.join("custom-providers.json"),
            provider,
            &target_base,
            &mut found,
        ) {
            found_in_live_cache = true;
        }
        // Only fall back to historical drift state when no live provider cache
        // currently lists this model, preventing stale drift entries from
        // resurrecting efforts that a live catalog already withdrew.
        if !found_in_live_cache {
            collect_drift_state_efforts(
                &state_dir.join("model_drift_state.json"),
                provider,
                &target_base,
                &mut found,
            );
        }
    }

    found.into_iter().collect()
}

#[cfg(test)]
#[path = "catalog_efforts_tests.rs"]
mod tests;
