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
use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Upper bound on any local provider catalog file read for effort discovery (4 MiB).
const MAX_CATALOG_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on discovered effort slugs returned for a single model.
const MAX_DISCOVERED_EFFORTS: usize = 32;

fn read_json_bounded(path: &Path) -> Option<Value> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())?;
    let dir = VerifiedDir::strict(parent).ok()?;
    let bytes = dir.bounded_read(file_name, MAX_CATALOG_FILE_BYTES).ok()?;
    let limits = Limits {
        max_bytes: MAX_CATALOG_FILE_BYTES,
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
    use super::{
        MAX_CATALOG_FILE_BYTES, discover_catalog_efforts, read_json_bounded,
    };
    use super::super::{
        DirectRequest, Provider, build_claude_resume_request_with_env, build_request_with_env,
    };
    use serde_json::json;
    use std::{
        collections::HashMap,
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        #[cfg(windows)]
        let base = base
            .to_str()
            .and_then(|s| s.strip_prefix(r"\\?\"))
            .filter(|s| !s.starts_with("UNC\\"))
            .map(PathBuf::from)
            .unwrap_or(base);
        let dir = base.join(format!(
            "fw-direct-catalog-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn link_dir(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    fn link_dir(target: &Path, link: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|o| o.status.success())
    }
    #[cfg(unix)]
    fn link_file(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    fn link_file(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_file(target, link).is_ok()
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

        // Legacy model caps (including gemini-helium) and hostile/unreported slugs stay rejected.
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

    #[test]
    fn rejects_helium_novel_slugs_even_when_advertised_on_disk() {
        let root = temp_dir("helium_cap");
        let skill_dir = root.join("skill");
        let daemon_dir = skill_dir.join("daemon");
        fs::create_dir_all(&daemon_dir).unwrap();
        fs::write(
            daemon_dir.join("model_drift_state.json"),
            serde_json::to_vec(&json!({
                "catalog_drift": [{
                    "provider": "antigravity",
                    "model_id": "gemini-helium",
                    "observed_efforts": ["low", "medium", "high", "xhigh", "max", "hyperthink"]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let env = make_env(&[("FW_SKILL_DIR", skill_dir)]);

        let err = build_request_with_env(
            Provider::Agy,
            "gemini-helium",
            Some("hyperthink"),
            "hi",
            &env,
        )
        .err()
        .expect("expected helium novel effort rejection");
        assert!(err.to_string().contains("unsupported reasoning effort"));

        let DirectRequest::Cli { command, .. } =
            build_request_with_env(Provider::Agy, "gemini-helium", Some("max"), "hi", &env)
                .unwrap()
        else {
            panic!("expected CLI");
        };
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.windows(2).any(|w| w == ["--effort", "xhigh"]));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_leaf_symlink_reparse_parent_redirect_oversize_and_malformed_json() {
        let root = temp_dir("neg_security");
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let valid_t3 = serde_json::to_vec(&json!({
            "enabled": true,
            "installed": true,
            "status": "ready",
            "models": [{
                "slug": "claude-opus-5-6",
                "capabilities": {
                    "optionDescriptors": [{
                        "id": "effort",
                        "options": [{"id": "high"}, {"id": "ultracode"}]
                    }]
                }
            }]
        }))
        .unwrap();
        let outside_file = outside.join("claudeAgent.json");
        fs::write(&outside_file, &valid_t3).unwrap();

        // 1. Parent directory symlink / junction must be rejected.
        let t3_redirect = root.join("t3_redirect");
        fs::create_dir_all(&t3_redirect).unwrap();
        let caches_link = t3_redirect.join("caches");
        assert!(link_dir(&outside, &caches_link), "create parent dir link/junction");
        assert!(read_json_bounded(&caches_link.join("claudeAgent.json")).is_none());
        let env_parent = make_env(&[("T3CODE_HOME", t3_redirect.clone())]);
        assert!(
            discover_catalog_efforts(
                Provider::Claude,
                "claude-opus-5-6",
                Some("ultracode"),
                &env_parent,
            )
            .is_empty()
        );
        let _ = fs::remove_dir(&caches_link);

        // 2. Leaf symlink / reparse point / hard link must be rejected.
        let leaf_dir = root.join("t3_leaf").join("caches");
        fs::create_dir_all(&leaf_dir).unwrap();
        let hard_linked = leaf_dir.join("hardlink.json");
        fs::hard_link(&outside_file, &hard_linked).unwrap();
        assert!(read_json_bounded(&hard_linked).is_none());
        let leaf_symlink = leaf_dir.join("claudeAgent.json");
        if link_file(&outside_file, &leaf_symlink) {
            assert!(read_json_bounded(&leaf_symlink).is_none());
            let env_leaf = make_env(&[("T3CODE_HOME", root.join("t3_leaf"))]);
            assert!(
                discover_catalog_efforts(
                    Provider::Claude,
                    "claude-opus-5-6",
                    Some("ultracode"),
                    &env_leaf,
                )
                .is_empty()
            );
            let _ = fs::remove_file(&leaf_symlink);
        }
        #[cfg(windows)]
        {
            let leaf_reparse = leaf_dir.join("reparse_leaf.json");
            assert!(link_dir(&outside, &leaf_reparse), "create leaf reparse junction");
            assert!(read_json_bounded(&leaf_reparse).is_none());
            let _ = fs::remove_dir(&leaf_reparse);
        }

        // 3. >4 MiB file must be rejected.
        let codex_dir = root.join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let oversize_path = codex_dir.join("models_cache.json");
        let prefix = br#"{"models":[{"slug":"gpt-6.4-nova","visibility":"list","supported_reasoning_levels":[{"effort":"deepthink"}]}]}"#;
        let mut oversized = Vec::with_capacity(MAX_CATALOG_FILE_BYTES + 1);
        oversized.extend_from_slice(&prefix[..prefix.len() - 1]);
        oversized.resize(MAX_CATALOG_FILE_BYTES, b' ');
        oversized.push(b'}');
        assert_eq!(oversized.len(), MAX_CATALOG_FILE_BYTES + 1);
        fs::write(&oversize_path, &oversized).unwrap();
        assert!(read_json_bounded(&oversize_path).is_none());
        let env_codex = make_env(&[("CODEX_HOME", codex_dir.clone())]);
        assert!(
            discover_catalog_efforts(
                Provider::Codex,
                "gpt-6.4-nova",
                Some("deepthink"),
                &env_codex,
            )
            .is_empty()
        );

        // 4. Invalid JSON and duplicate-key JSON must be rejected by parse_strict.
        fs::write(&oversize_path, b"{not valid json").unwrap();
        assert!(read_json_bounded(&oversize_path).is_none());

        fs::write(
            &oversize_path,
            br#"{"models":[],"models":[{"slug":"gpt-6.4-nova","visibility":"list","supported_reasoning_levels":[{"effort":"deepthink"}]}]}"#,
        )
        .unwrap();
        assert!(read_json_bounded(&oversize_path).is_none());
        assert!(
            discover_catalog_efforts(
                Provider::Codex,
                "gpt-6.4-nova",
                Some("deepthink"),
                &env_codex,
            )
            .is_empty()
        );

        let _ = fs::remove_dir_all(&root);
    }
}
