//! Tests for on-disk catalog effort discovery, byte ceilings, symlink/reparse
//! rejection, legacy caps, and withdrawn-effort pruning.

use super::{
    MAX_CATALOG_FILE_BYTES, MAX_DRIFT_FILE_BYTES, discover_catalog_efforts, read_json_bounded,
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
    assert!(
        read_json_bounded(&caches_link.join("claudeAgent.json"), MAX_CATALOG_FILE_BYTES).is_none()
    );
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
    assert!(read_json_bounded(&hard_linked, MAX_CATALOG_FILE_BYTES).is_none());
    let leaf_symlink = leaf_dir.join("claudeAgent.json");
    if link_file(&outside_file, &leaf_symlink) {
        assert!(read_json_bounded(&leaf_symlink, MAX_CATALOG_FILE_BYTES).is_none());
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
        assert!(read_json_bounded(&leaf_reparse, MAX_CATALOG_FILE_BYTES).is_none());
        let _ = fs::remove_dir(&leaf_reparse);
    }

    // 3. >4 MiB catalog cache and >1 MiB model_drift_state.json must be rejected.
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
    assert!(read_json_bounded(&oversize_path, MAX_CATALOG_FILE_BYTES).is_none());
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

    let skill_dir = root.join("oversize_drift_skill");
    let daemon_dir = skill_dir.join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();
    let drift_prefix = br#"{"catalog_drift":[{"provider":"antigravity","model_id":"gemini-5-neon","observed_efforts":["high","hyperthink"]}]}"#;
    let mut oversize_drift = Vec::with_capacity(MAX_DRIFT_FILE_BYTES + 1);
    oversize_drift.extend_from_slice(&drift_prefix[..drift_prefix.len() - 1]);
    oversize_drift.resize(MAX_DRIFT_FILE_BYTES, b' ');
    oversize_drift.push(b'}');
    assert_eq!(oversize_drift.len(), MAX_DRIFT_FILE_BYTES + 1);
    fs::write(daemon_dir.join("model_drift_state.json"), &oversize_drift).unwrap();
    let env_drift = make_env(&[("FW_SKILL_DIR", skill_dir)]);
    assert!(
        discover_catalog_efforts(
            Provider::Agy,
            "gemini-5-neon",
            Some("hyperthink"),
            &env_drift,
        )
        .is_empty()
    );

    // 4. Invalid JSON and duplicate-key JSON must be rejected by parse_strict.
    fs::write(&oversize_path, b"{not valid json").unwrap();
    assert!(read_json_bounded(&oversize_path, MAX_CATALOG_FILE_BYTES).is_none());

    fs::write(
        &oversize_path,
        br#"{"models":[],"models":[{"slug":"gpt-6.4-nova","visibility":"list","supported_reasoning_levels":[{"effort":"deepthink"}]}]}"#,
    )
    .unwrap();
    assert!(read_json_bounded(&oversize_path, MAX_CATALOG_FILE_BYTES).is_none());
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

#[test]
fn withdrawn_efforts_are_not_resurrected_from_stale_drift_or_older_caches() {
    let root = temp_dir("withdrawn_efforts");
    let t3_caches = root.join("t3").join("caches");
    let codex_home = root.join("codex");
    let skill_dir = root.join("skill");
    let daemon_dir = skill_dir.join("daemon");
    fs::create_dir_all(&t3_caches).unwrap();
    fs::create_dir_all(&codex_home).unwrap();
    fs::create_dir_all(&daemon_dir).unwrap();

    // Live T3 Claude cache withdrew `ultracode` from claude-opus-5-6.
    fs::write(
        t3_caches.join("claudeAgent.json"),
        serde_json::to_vec(&json!({
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T10:00:00Z",
            "models": [{
                "slug": "claude-opus-5-6",
                "capabilities": {
                    "optionDescriptors": [{"id": "effort", "options": [{"id": "high"}]}]
                }
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    // Older T3 Codex cache still lists `deepthink`, while newer Codex cache withdrew it.
    fs::write(
        t3_caches.join("codex.json"),
        serde_json::to_vec(&json!({
            "enabled": true,
            "installed": true,
            "status": "ready",
            "checkedAt": "2026-12-22T09:00:00Z",
            "models": [{
                "slug": "gpt-6.4-nova",
                "capabilities": {
                    "optionDescriptors": [{"id": "reasoningEffort", "options": [{"id": "high"}, {"id": "deepthink"}]}]
                }
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        codex_home.join("models_cache.json"),
        serde_json::to_vec(&json!({
            "fetched_at": "2026-12-22T10:00:00Z",
            "models": [{
                "slug": "gpt-6.4-nova",
                "visibility": "list",
                "supported_reasoning_levels": [{"effort": "high"}]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    // Stale drift state still has old `ultracode` for claude-opus-5-6 AND
    // both an older and newer entry for gemini-5-neon where `hyperthink` was withdrawn.
    fs::write(
        daemon_dir.join("model_drift_state.json"),
        serde_json::to_vec(&json!({
            "catalog_drift": [
                {"provider": "claudeAgent", "model_id": "claude-opus-5-6", "detected_at_ms": 1000, "observed_efforts": ["high", "ultracode"]},
                {"provider": "antigravity", "model_id": "gemini-5-neon", "detected_at_ms": 1000, "observed_efforts": ["high", "hyperthink"]},
                {"provider": "antigravity", "model_id": "gemini-5-neon", "detected_at_ms": 2000, "observed_efforts": ["high"]}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let env = make_env(&[
        ("T3CODE_HOME", root.join("t3")),
        ("CODEX_HOME", codex_home),
        ("FW_SKILL_DIR", skill_dir),
    ]);
    assert!(build_request_with_env(Provider::Claude, "claude-opus-5-6", Some("ultracode"), "hi", &env).is_err());
    assert!(build_request_with_env(Provider::Codex, "gpt-6.4-nova", Some("deepthink"), "hi", &env).is_err());
    assert!(build_request_with_env(Provider::Agy, "gemini-5-neon", Some("hyperthink"), "hi", &env).is_err());
    let _ = fs::remove_dir_all(&root);
}
