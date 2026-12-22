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
};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
};

/// Upper bound on any local provider catalog file read for effort discovery (4 MiB).
const MAX_CATALOG_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Upper bound on discovered effort slugs returned for a single model.
const MAX_DISCOVERED_EFFORTS: usize = 32;

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn read_json_bounded(path: &Path) -> Option<Value> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() || meta.len() > MAX_CATALOG_FILE_BYTES {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_CATALOG_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_CATALOG_FILE_BYTES {
        return None;
    }
    let limits = Limits {
        max_bytes: MAX_CATALOG_FILE_BYTES as usize,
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

fn collect_t3_cache_efforts(path: &Path, target_base: &str, out: &mut BTreeSet<String>) {
    let Some(record) = read_json_bounded(path) else {
        return;
    };
    if !t3_cache_ready(&record) {
        return;
    }
    for model in record["models"].as_array().into_iter().flatten() {
        let Some(slug) = model["slug"].as_str() else {
            continue;
        };
        if normalized_model_base(slug) != target_base {
            continue;
        }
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
                    insert_valid_effort(out, id);
                }
            }
        }
    }
}

fn collect_codex_cache_efforts(path: &Path, target_base: &str, out: &mut BTreeSet<String>) {
    let Some(doc) = read_json_bounded(path) else {
        return;
    };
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
        for level in model["supported_reasoning_levels"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(effort) = level["effort"].as_str() {
                insert_valid_effort(out, effort);
            }
        }
    }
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
    let Some(doc) = read_json_bounded(path) else {
        return;
    };
    for entry in doc["catalog_drift"].as_array().into_iter().flatten() {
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
) {
    let Some(doc) = read_json_bounded(path) else {
        return;
    };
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
            for effort in model["effort_levels"].as_array().into_iter().flatten() {
                if let Some(slug) = effort.as_str() {
                    insert_valid_effort(out, slug);
                }
            }
        }
    }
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

    if let Some(cache_name) = match provider {
        Provider::Claude => Some("claudeAgent"),
        Provider::Codex => Some("codex"),
        Provider::Agy => Some("antigravity"),
        Provider::Bonsai => None,
    } {
        let t3_home = env_lookup("T3CODE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".t3")));
        if let Some(root) = t3_home {
            collect_t3_cache_efforts(
                &root.join("caches").join(format!("{cache_name}.json")),
                &target_base,
                &mut found,
            );
        }
    }

    if provider == Provider::Codex {
        let codex_home = env_lookup("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".codex")));
        if let Some(root) = codex_home {
            collect_codex_cache_efforts(&root.join("models_cache.json"), &target_base, &mut found);
        }
    }

    if let Some(state_dir) = resolve_default_skill_dir(env_lookup, Path::is_dir)
        .map(|dir| dir.join(DAEMON_STATE_SUBDIR))
    {
        collect_drift_state_efforts(
            &state_dir.join("model_drift_state.json"),
            provider,
            &target_base,
            &mut found,
        );
        collect_custom_provider_efforts(
            &state_dir.join("custom-providers.json"),
            provider,
            &target_base,
            &mut found,
        );
    }

    found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::super::{
        DirectRequest, Provider, build_claude_resume_request_with_env, build_request_with_env,
    };
    use serde_json::json;
    use std::{
        collections::HashMap,
        ffi::OsString,
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fw-direct-catalog-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_env(pairs: &[(&str, PathBuf)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.as_os_str().to_os_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn production_request_builder_accepts_newly_discovered_catalog_effort_slugs() {
        let root = temp_dir("prod_catalog_efforts");
        let t3_caches = root.join("t3").join("caches");
        let codex_home = root.join("codex");
        let skill_dir = root.join("skill");
        let daemon_dir = skill_dir.join("daemon");
        fs::create_dir_all(&t3_caches).unwrap();
        fs::create_dir_all(&codex_home).unwrap();
        fs::create_dir_all(&daemon_dir).unwrap();

        // T3 Claude cache advertises novel `ultracode` effort for claude-opus-5-6
        // AND (maliciously/erroneously) for legacy claude-opus-4-6.
        fs::write(
            t3_caches.join("claudeAgent.json"),
            serde_json::to_vec(&json!({
                "enabled": true,
                "installed": true,
                "status": "ready",
                "models": [
                    {
                        "slug": "claude-opus-5-6",
                        "capabilities": {
                            "optionDescriptors": [{
                                "id": "effort",
                                "options": [{"id": "high"}, {"id": "ultracode"}, {"id": "--inject"}]
                            }]
                        }
                    },
                    {
                        "slug": "claude-opus-4-6",
                        "capabilities": {
                            "optionDescriptors": [{
                                "id": "effort",
                                "options": [{"id": "high"}, {"id": "ultracode"}]
                            }]
                        }
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        // Codex discovery cache advertises novel `deepthink` effort for gpt-6.4-nova.
        fs::write(
            codex_home.join("models_cache.json"),
            serde_json::to_vec(&json!({
                "models": [{
                    "slug": "gpt-6.4-nova",
                    "visibility": "list",
                    "supported_reasoning_levels": [
                        {"effort": "high"},
                        {"effort": "deepthink"}
                    ]
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        // Daemon model_drift_state.json records novel `hyperthink` for gemini-5-neon.
        fs::write(
            daemon_dir.join("model_drift_state.json"),
            serde_json::to_vec(&json!({
                "catalog_drift": [{
                    "provider": "antigravity",
                    "model_id": "gemini-5-neon",
                    "observed_efforts": ["high", "hyperthink"]
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        let env = make_env(&[
            ("T3CODE_HOME", root.join("t3")),
            ("CODEX_HOME", codex_home),
            ("FW_SKILL_DIR", skill_dir),
        ]);

        // Production build_request path admits discovered Claude effort slug.
        let DirectRequest::Cli { command, .. } =
            build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("ultracode"), "hi", &env)
                .unwrap()
        else {
            panic!("expected CLI");
        };
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--effort", "ultracode"]));

        // Production Claude resume builder admits discovered Claude effort slug too.
        let DirectRequest::Cli { command, .. } = build_claude_resume_request_with_env(
            "claude-opus-5-6",
            Some("ultracode"),
            Some("sess_1"),
            Some("continue"),
            &env,
        )
        .unwrap() else {
            panic!("expected CLI");
        };
        let resume_args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(resume_args.windows(2).any(|w| w == ["--effort", "ultracode"]));

        // Production build_request path admits discovered Codex effort slug.
        let DirectRequest::Cli { command, .. } =
            build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env)
                .unwrap()
        else {
            panic!("expected CLI");
        };
        let codex_args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            codex_args
                .iter()
                .any(|a| a == r#"model_reasoning_effort="deepthink""#)
        );

        // Production build_request path admits discovered Antigravity effort slug from drift state.
        let DirectRequest::Cli { command, .. } =
            build_request_with_env(Provider::Agy, "gemini-5-neon", Some("hyperthink"), "hi", &env)
                .unwrap()
        else {
            panic!("expected CLI");
        };
        let agy_args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(agy_args.windows(2).any(|w| w == ["--effort", "hyperthink"]));

        // Legacy model caps and hostile/unreported slugs stay rejected.
        assert!(
            build_request_with_env(Provider::Claude, "claude-opus-4-6", Some("ultracode"), "hi", &env)
                .is_err()
        );
        assert!(
            build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("--inject"), "hi", &env)
                .is_err()
        );
        assert!(
            build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("unlisted"), "hi", &env)
                .is_err()
        );
        assert!(
            build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("ultracode"), "hi", |_| None)
                .is_err()
        );

        let _ = fs::remove_dir_all(&root);
    }
}
